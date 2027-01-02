//! Big Picture Cloud Save Conflict Review modal.
//!
//! Safety invariants:
//! - Never auto-resolves a cloud save conflict or silently overwrites saves.
//! - Always opens with focus on `Cancel` (safe, non-destructive default).
//! - Source cards only stage a window-local draft; independent Continue acts
//!   on it once, on a fresh frame (never on open or while switching receipt).
//! - Latches each accepted confirmation until focus explicitly moves, so
//!   rapid controller button spam cannot activate two actions in a row.
//! - Presents clear local vs cloud metadata (file count, latest modified
//!   timestamp, total size, and drive location: Internal vs SD card).
//! - Disables `Use cloud & back up local first` whenever no conflicting file
//!   has a remote cloud copy (`offline_ui::can_restore_cloud`), and preserves
//!   local-only Auto-Cloud files untouched when restoring remote conflicts.
//! - Re-validates destructive choices against the live report before applying
//!   them, and never auto-resolves a conflict on open or receipt change.

use super::{BigPicture, Dir, Frame, Press, focus::Hit, handoff, nav_sound::{self, Cue}, paint, screens, steam_ui::modals::{self, zoo}};
use crate::app::SteamApp;
use egui::{Align2, Color32, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, CloudReport, SteamId};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
use ui::{icons, widgets as w};

/// Whether the game's local saves/install live on internal storage or an SD card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DriveLocation {
    Internal,
    SdCard,
}

impl DriveLocation {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Internal => t!("Internal"),
            Self::SdCard => t!("SD card"),
        }
    }

    /// Classify an installation path (and optional resolved mount point) as
    /// `Internal` vs `SD card`.
    pub(crate) fn classify(install_dir: &Path, _steam_root: &Path, mount_point: Option<&Path>) -> Self {
        // The scanned mount wins over path labels. Neither a game title nor
        // a folder below steamapps identifies the physical save source.
        if is_sd_card_path(mount_point.unwrap_or(install_dir)) { Self::SdCard } else { Self::Internal }
    }

    pub(crate) fn for_install(app: &SteamApp, install_dir: &Path) -> Self {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mount = app
            .local
            .installations
            .iter()
            .chain(&app.local.games)
            .find(|g| g.install_dir == install_dir)
            .and_then(|g| local::odin_storage::scanned_library(&g.library).ok())
            .map(|id| id.mount_point().to_path_buf());
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let mount: Option<PathBuf> = None;
        Self::classify(install_dir, &app.local.steam_root, mount.as_deref())
    }
}

fn is_sd_card_path(path: &Path) -> bool {
    let raw = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let raw = raw.split("/steamapps/").next().unwrap_or(&raw);
    if raw.starts_with("/run/media/") || raw.starts_with("/media/") {
        return true;
    }
    if let Some(rest) = raw.strip_prefix("/mnt/") {
        let first = rest.split('/').next().unwrap_or("");
        if first.starts_with("sd")
            || first.starts_with("mmc")
            || first.starts_with("microsd")
            || first == "media"
            || first == "external"
        {
            return true;
        }
    }
    raw.split('/').any(|seg| {
        seg.contains("mmcblk")
            || seg.contains("sdcard")
            || seg.contains("microsd")
            || seg.contains("sd_card")
            || seg.contains("sd-card")
    })
}

/// Aggregated local vs cloud metadata shown in the conflict review UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConflictSummary {
    pub local_file_count: usize,
    pub local_latest_time: u64,
    pub local_total_bytes: u64,
    pub cloud_file_count: usize,
    pub cloud_latest_time: u64,
    pub cloud_total_bytes: u64,
    local_size_exact: bool,
    cloud_size_exact: bool,
    cloud_pair_incomplete: bool,
    pub drive: DriveLocation,
    pub can_use_cloud: bool,
}

impl ConflictSummary {
    pub(crate) fn from_report(report: &CloudReport, drive: DriveLocation) -> Self {
        let local_file_count = report.conflicts.len();
        // The latest known timestamp is not necessarily the latest version
        // when any of the conflicting files has no verified modified time.
        let local_latest_time = report
            .conflicts
            .iter()
            .try_fold(0u64, |latest, c| (c.local_time != 0).then(|| latest.max(c.local_time)))
            .unwrap_or(0);
        // The local hash scan provides an actual byte count, including zero.
        let local_size = report.conflicts.iter().try_fold(0u64, |sum, c| sum.checked_add(c.local_size));

        let mut cloud_file_count = 0usize;
        let mut cloud_latest_time = 0u64;
        let mut cloud_total_bytes = 0u64;
        let mut cloud_times_known = true;
        let mut cloud_size_exact = true;
        let mut cloud_pair_incomplete = false;
        let remote: BTreeMap<_, _> = report.files.iter().map(|f| (f.name.as_str(), f)).collect();
        for c in &report.conflicts {
            if let Some(f) = remote.get(c.name.as_str()) {
                cloud_file_count += 1;
                cloud_pair_incomplete |= f.time != c.cloud_time || f.size != c.cloud_size;
                let time = reviewed_cloud_time(c, f);
                cloud_latest_time = cloud_latest_time.max(time);
                cloud_times_known &= time != 0;
                // The raw size must belong to this exact listed version.
                // Legacy or mixed metadata cannot make a verified total.
                cloud_size_exact &= f.reported_size() == Some(c.cloud_size)
                    && f.time == c.cloud_time
                    && cloud_total_bytes.checked_add(f.size).is_some();
                cloud_total_bytes = cloud_total_bytes.saturating_add(f.size);
            } else if has_cloud_metadata(c) {
                // A partial listing must not become a complete local-only
                // comparison while the conflict still names a cloud version.
                cloud_pair_incomplete = true;
                cloud_times_known = false;
                cloud_size_exact = false;
            }
        }

        Self {
            local_file_count,
            local_latest_time,
            local_total_bytes: local_size.unwrap_or(u64::MAX),
            cloud_file_count,
            cloud_latest_time: if cloud_times_known { cloud_latest_time } else { 0 },
            cloud_total_bytes,
            local_size_exact: local_file_count != 0 && local_size.is_some(),
            cloud_size_exact: cloud_file_count != 0 && cloud_size_exact,
            cloud_pair_incomplete,
            drive,
            can_use_cloud: cloud_file_count != 0 && report_ready(report),
        }
    }

    #[cfg(test)]
    fn local_size_label(&self) -> String {
        review_size_label(self.local_size_exact.then_some(self.local_total_bytes))
    }

    #[cfg(test)]
    fn cloud_size_label(&self) -> String {
        review_size_label(self.cloud_size_exact.then_some(self.cloud_total_bytes))
    }

    fn cloud_files_label(&self) -> String {
        if self.cloud_pair_incomplete { t!("Not measured").to_owned() }
        else if self.cloud_file_count == 0 { t!("No cloud copy").to_owned() }
        else { file_count_label(self.cloud_file_count) }
    }

    fn size_labels(&self) -> (String, String) {
        distinct_size_labels(
            self.local_size_exact.then_some(self.local_total_bytes),
            self.cloud_size_exact.then_some(self.cloud_total_bytes),
        )
    }
}

/// Explicit user decisions in the conflict review modal.
/// `Cancel` is always the first option and the default focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ConflictAction {
    Cancel,
    KeepLocalUpload,
    UseCloudWithBackup,
    PlayWithoutSyncing,
    CheckAgain,
}

impl ConflictAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cancel => t!("Cancel"),
            Self::KeepLocalUpload => t!("Keep local & upload"),
            Self::UseCloudWithBackup => t!("Use cloud & back up local first"),
            Self::PlayWithoutSyncing => t!("Play without syncing"),
            Self::CheckAgain => t!("Refresh cloud files"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Cancel => icons::X,
            Self::KeepLocalUpload => icons::DESKTOP,
            Self::UseCloudWithBackup => icons::DOWNLOAD,
            Self::PlayWithoutSyncing => icons::PLAY,
            Self::CheckAgain => icons::REFRESH,
        }
    }

    fn kind(self) -> paint::Kind {
        match self {
            Self::Cancel => paint::Kind::Secondary,
            Self::KeepLocalUpload => paint::Kind::Primary,
            Self::UseCloudWithBackup => paint::Kind::Secondary,
            Self::PlayWithoutSyncing => paint::Kind::Muted,
            Self::CheckAgain => paint::Kind::Secondary,
        }
    }
}

/// UI controls are not backend actions: Continue is the only control that
/// can consume a source draft. Never pass a source-card click to the RPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ReviewControl {
    Action(ConflictAction),
    Continue,
}

impl ReviewControl {
    /// These controls never consume a staged source. Their own complete
    /// label and hit rectangle still have to fit on this frame.
    fn safe_without_comparison(self) -> bool {
        matches!(self, Self::Action(ConflictAction::Cancel | ConflictAction::CheckAgain))
    }

    fn label(self) -> &'static str {
        match self {
            Self::Action(action) => action.label(),
            Self::Continue => t!("Continue"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Action(action) => action.icon(),
            Self::Continue => icons::PLAY,
        }
    }

    fn kind(self) -> paint::Kind {
        match self {
            Self::Action(action) => action.kind(),
            Self::Continue => paint::Kind::Primary,
        }
    }
}

type ReviewTarget = (ReviewControl, Rect);

enum ReviewPresentation<'a> {
    #[cfg(test)]
    Logical(Option<&'a [ReviewControl]>),
    Painted(&'a [ReviewTarget]),
}

impl ReviewPresentation<'_> {
    fn contains(&self, control: ReviewControl) -> bool {
        match self {
            #[cfg(test)]
            Self::Logical(controls) => controls.is_none_or(|controls| controls.contains(&control)),
            Self::Painted(targets) => targets.iter().any(|&(target, _)| target == control),
        }
    }
}

fn is_source(action: ConflictAction) -> bool {
    matches!(action, ConflictAction::UseCloudWithBackup | ConflictAction::KeepLocalUpload)
}

pub(crate) fn available_actions(can_use_cloud: bool, held_launch: bool) -> Vec<ConflictAction> {
    let mut out = Vec::with_capacity(4);
    out.push(ConflictAction::Cancel);
    out.push(ConflictAction::KeepLocalUpload);
    if can_use_cloud {
        out.push(ConflictAction::UseCloudWithBackup);
    }
    if held_launch {
        out.push(ConflictAction::PlayWithoutSyncing);
    }
    out
}

pub(crate) fn file_count_label(count: usize) -> String {
    i18n::counts::FILES.format(count as u64)
}

pub(crate) fn timestamp_label(unix: u64) -> String {
    let lang = i18n::language();
    timestamp_label_with_clock(unix, lang, BigPicture::launcher_clock_uses_24h())
}

fn timestamp_label_with_clock(unix: u64, lang: i18n::Lang, use_24h: bool) -> String {
    if unix == 0 {
        "\u{2014}".to_string()
    } else {
        // The compared versions can differ by seconds. Don't present UTC as local.
        ui::utc_timestamp(unix, lang, use_24h)
    }
}

fn review_size_label(bytes: Option<u64>) -> String {
    bytes.map(ui::bytes).unwrap_or_else(|| "\u{2014}".to_owned())
}

/// Keep distinct known byte counts visibly distinguishable even when rounded
/// display units (e.g. `1.0 KB` vs `1.0 KB`) would otherwise collide.
fn distinct_size_labels(a: Option<u64>, b: Option<u64>) -> (String, String) {
    match (a, b) {
        (Some(x), Some(y)) if x != y => {
            let fx = ui::bytes(x);
            let fy = ui::bytes(y);
            if fx == fy {
                (format!("{fx} ({x} {})", t!("B")), format!("{fy} ({y} {})", t!("B")))
            } else {
                (fx, fy)
            }
        }
        _ => (review_size_label(a), review_size_label(b)),
    }
}

fn restore_space_notice(
    space: Option<model::RestoreSpace>,
) -> (&'static str, std::borrow::Cow<'static, str>, bool) {
    use model::RestoreSpace;
    match space {
        Some(RestoreSpace::Measured { required, available }) if required > available => {
            let (need, free) = distinct_size_labels(Some(required), Some(available));
            let msg = t!("Not enough space: need {need}, {free} free",
                need = need, free = free);
            (icons::WARNING, std::borrow::Cow::Owned(msg.to_string()), true)
        }
        Some(RestoreSpace::Measured { required, available }) => {
            let (need_size, free_size) = distinct_size_labels(Some(required), Some(available));
            let need = t!("Space required: {size}", size = need_size);
            let free = t!("Available: {size}", size = free_size);
            (icons::SHIELD, std::borrow::Cow::Owned(format!("{need} · {free}")), false)
        }
        Some(RestoreSpace::Unknown) | None => {
            (icons::WARNING, std::borrow::Cow::Borrowed(t!("Free space is unknown")), true)
        }
    }
}

/// Split a bounded conflict-file preview into visible rows and overflow rows.
pub(crate) fn preview_conflicts(total: usize, max_rows: usize) -> (usize, usize) {
    let shown = total.min(max_rows);
    (shown, total - shown)
}

/// Dynamically clamp the number of visible conflict file rows to the vertical
/// budget remaining above the backup note and bottom action buttons so the
/// file list never overlaps the action bar at higher UI scales.
pub(crate) fn clamp_visible_conflicts(
    total: usize,
    max_rows: usize,
    avail_h: f32,
    file_row_h: f32,
    extra_row_h: f32,
    block_pad: f32,
) -> (usize, usize) {
    if total == 0 || file_row_h <= 0.0 || avail_h <= 0.0 {
        return (0, total);
    }
    let limit = total.min(max_rows);
    for shown in (1..=limit).rev() {
        let extra = total - shown;
        let needed = shown as f32 * file_row_h
            + if extra > 0 { extra_row_h } else { 0.0 }
            + block_pad;
        if needed <= avail_h + 0.5 {
            return (shown, extra);
        }
    }
    (0, total)
}

/// Format the overflow row for a truncated conflict-file list.
#[cfg(test)]
pub(crate) fn extra_files_label(extra: usize) -> Option<String> {
    if extra == 0 {
        None
    } else {
        Some(i18n::counts::MORE_FILES.format(extra as u64))
    }
}

/// Human-friendly, length-bounded file name for the narrow preview rows.
/// Empty names, trailing separators and control characters are handled
/// without panicking or leaving a blank row.
#[cfg(test)]
pub(crate) fn file_display_name(name: &str, max_chars: usize) -> String {
    let base = name.rsplit(['/', '\\', '%']).find(|part| !part.is_empty()).unwrap_or("");
    let cleaned: String = base.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let cleaned = cleaned.trim();
    let text = if cleaned.is_empty() { "—" } else { cleaned };
    let limit = max_chars.max(1);
    if text.chars().count() <= limit {
        return text.to_string();
    }
    if limit == 1 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(limit - 1).collect();
    out.push('…');
    out
}

// A review may contain Steam root tokens, but never metadata or traversal targets.
// Normalizing separators and case here is conservative on case-sensitive volumes:
// ambiguous rollback destinations require a fresh scan, not a partial overwrite.
fn review_path_key(name: &str) -> Option<String> {
    let key = name.replace('\\', "/").to_ascii_lowercase();
    let tail = if let Some(rooted) = key.strip_prefix('%') {
        let (token, tail) = rooted.split_once('%')?;
        if token.is_empty() || token.contains('/') { return None; }
        tail.strip_prefix('/').unwrap_or(tail)
    } else { key.as_str() };
    if key.chars().any(char::is_control) || key.contains(':')
        || tail.split('/').any(|p| p.trim().is_empty() || p == "." || p == ".."
            || p.ends_with(['.', ' ']) || p == "remotecache.vdf" || p.ends_with(".sircloud")) {
        return None;
    }
    Some(key)
}

/// Only the exact current held review can be continued without syncing.
pub(crate) fn scoped_bypass_reason() -> &'static str {
    t!("Playing without syncing requires the current reviewed launch. No save changes are made by this choice.")
}

pub(crate) fn issue_reason(issue: client::cloud::CloudIssue) -> &'static str {
    use client::cloud::CloudIssue::*;
    match issue {
        Interrupted => t!("Steam Cloud sync was interrupted. Refresh after reconnecting."),
        PermissionChanged => t!("Steam Cloud permission or destination changed. Check the current saves again."),
        SessionChanged => t!("The connection changed. The sync result may be unknown. Check again."),
        Cancelled => t!("Cloud operation was cancelled before I/O"),
        Timeout => t!("Steam Cloud did not respond in time. Check again."),
        Failed => t!("Steam Cloud did not finish. Check the connection and review both saves again."),
        ReviewChanged => t!("The saves changed. Review the latest versions and choose again."),
    }
}

/// New verified report, not a late completion of the old choice.
pub(crate) fn replacement_for_terminal_choice<'a>(state: &'a client::State,
    old: &CloudReport, scope: client::LaunchScope, watch: &ChoiceWatch) -> Option<(client::LaunchScope, &'a CloudReport)> {
    let (origin, report) = replacement_for_choice(state, old, Some(scope), watch)?;
    Some((origin?, report))
}

fn replacement_for_choice<'a>(state: &'a client::State, old: &CloudReport,
    origin: Option<client::LaunchScope>, watch: &ChoiceWatch,
) -> Option<(Option<client::LaunchScope>, &'a CloudReport)> {
    if !watch.current(state) || !watch.terminal() || watch.ticket.origin() != origin
        || !watch.ticket.matches_review_report(old)
    {
        return None;
    }
    // Once a held retry was sent, it belongs to its own exact same-turn
    // request. A late generic report cannot stand in for that receipt.
    let (next, latest) = match origin {
        Some(scope) => {
            let next = if watch.failed() && watch.held_retry.is_none() {
                watch.accepted_successor(state, scope, old).unwrap_or(scope)
            } else {
                scope
            };
            (Some(next), current_held_review(state, next)?)
        }
        None => {
            let report = state.cloud.get(&old.app_id)?;
            if verified_origin(state, report) != Some(None) { return None; }
            (None, report)
        }
    };
    if same_live_report(old, latest) { return None; }
    if let Some(retry) = &watch.held_retry {
        let refreshed = retry.replacement(state, old, origin?)?;
        if !same_live_report(refreshed, latest) { return None; }
    }
    Some((next, latest))
}
/// State's current-account terminal inbox is consumed once, independent of
/// modal lifetime or presentation mode. Never equate launch continuation with
/// a spawned/started game or say that already-performed writes were undone.
pub(crate) fn choice_terminal_notice(status:&client::CloudChoiceStatus)->Option<&'static str>{
    use client::CloudChoiceStatus::*;
    match status {
        Completed{continued_launch:true}=>Some(t!("Cloud review completed. Launch continuation accepted; wait for the game to start.")),
        Completed{continued_launch:false}=>Some(t!("Cloud choice completed. No game launch was confirmed.")),
        Cancelled=>Some(t!("Cancellation confirmed. Completed save changes are not undone.")),
        Rejected(_)=>Some(t!("The request was rejected. Review the latest saves before choosing again.")),
        Failed(reason)=>Some(issue_reason(client::cloud::CloudIssue::from_choice_failure(reason))),
        _=>None,
    }
}

fn same_live_report(a: &CloudReport, b: &CloudReport) -> bool {
    a.app_id != 0 && a.app_id == b.app_id && report_ready(a) && report_ready(b)
        && matches!((&a.review, &b.review), (Some(x), Some(y)) if Arc::ptr_eq(x, y))
        && same_review_rows(a, b)
}

fn same_review_rows(a: &CloudReport, b: &CloudReport) -> bool {
    a.conflicts.iter().map(|c| (&c.name, c.local_time, c.local_size, c.cloud_time, c.cloud_size))
        .eq(b.conflicts.iter().map(|c| (&c.name, c.local_time, c.local_size, c.cloud_time, c.cloud_size)))
        // A legacy/unknown size and a verified zero are different visible
        // versions even when the numeric metadata and opaque token agree.
        && a.files.iter().map(|f| (&f.name, &f.raw, f.time, f.size, f.size_reported))
            .eq(b.files.iter().map(|f| (&f.name, &f.raw, f.time, f.size, f.size_reported)))
}

// Free blocks can fluctuate while a dialog is open. Treat at least one
// display step (never below one 4 KiB block) as material unless the exact
// required bytes, shortage boundary, or measurement provenance changed.
fn restore_space_changed(a: Option<model::RestoreSpace>, b: Option<model::RestoreSpace>) -> bool {
    use model::RestoreSpace::Measured;
    match (a, b) {
        (Some(Measured { required: old_need, available: old_free }),
         Some(Measured { required: new_need, available: new_free })) => {
            let mut unit = 1u64;
            while unit < (1 << 40) && old_free.max(new_free) / unit >= 1024 {
                unit *= 1024;
            }
            old_need != new_need || (old_free < old_need) != (new_free < new_need)
                || old_free.abs_diff(new_free) >= (unit / 10).max(4096)
        }
        _ => a != b,
    }
}

// The actor emits local-only conflicts with both cloud fields zero. A real
// listed copy can also have zero/missing metadata; its exact listing row is
// still required. A missing row with positive version metadata is ambiguous,
// never consent for an upload or a partial cloud restore.
fn has_cloud_metadata(c: &model::CloudConflict) -> bool {
    c.cloud_time != 0 || c.cloud_size != 0
}

fn report_ready(report: &CloudReport) -> bool {
    if report.app_id == 0 || report.conflicts.is_empty() || !report.errors.is_empty() || report.review.is_none() {
        return false;
    }
    let mut conflicts = BTreeMap::new();
    let mut targets = BTreeSet::new();
    if !report.conflicts.iter().all(|c| review_path_key(&c.name).is_some_and(|k| targets.insert(k))
        && conflicts.insert(c.name.as_str(), c).is_none()) {
        return false;
    }
    // Remote display names and backend object names must both be unambiguous
    // for the selected rollback set. A genuinely local-only row needs neither.
    let mut names = BTreeSet::new();
    let mut objects = BTreeSet::new();
    report.files.iter().all(|f| conflicts.get(f.name.as_str()).is_none_or(|c| {
        review_path_key(&f.raw).is_some_and(|k| objects.insert(k)) && names.insert(f.name.as_str())
            && f.size == c.cloud_size && f.time == c.cloud_time
    })) && conflicts.iter().all(|(name, c)| names.contains(name) || !has_cloud_metadata(c))
}

/// Whether an explicit action can safely be applied to this report right now.
/// Destructive overwrite paths are re-checked at confirmation time so a stale
/// session can never resolve a partial or changed conflict set.
pub(crate) fn action_allowed(action: ConflictAction, report: &CloudReport, held_launch: bool) -> bool {
    match action {
        ConflictAction::Cancel => true,
        ConflictAction::KeepLocalUpload | ConflictAction::CheckAgain => report_ready(report),
        ConflictAction::UseCloudWithBackup => report_ready(report)
            && crate::offline_ui::can_restore_cloud(report)
            && !report.restore_space().is_some_and(model::RestoreSpace::insufficient),
        ConflictAction::PlayWithoutSyncing => held_launch && report_ready(report),
    }
}

/// Unique, non-empty conflict names in a stable order.
pub(crate) fn conflict_names(report: &CloudReport) -> Vec<String> {
    let mut names = Vec::with_capacity(report.conflicts.len());
    for conflict in &report.conflicts {
        if !conflict.name.is_empty() && !names.contains(&conflict.name) {
            names.push(conflict.name.clone());
        }
    }
    names
}

/// Build the explicit `ConflictChoice` for `ConflictAction::UseCloudWithBackup`:
/// restores all conflicts that have a remote copy while keeping local-only
/// Auto-Cloud files out of `keep_cloud` so they are never deleted or rejected.
pub(crate) fn cloud_restore_choice(report: &CloudReport) -> client::cloud::ConflictChoice {
    if !action_allowed(ConflictAction::UseCloudWithBackup, report, false) {
        return client::cloud::ConflictChoice::Cancel;
    }
    let (remote_conflicts, local_only) = crate::offline_ui::partition_conflicts(report);
    client::cloud::ConflictChoice::PerFile {
        keep_local: local_only,
        keep_cloud: remote_conflicts,
    }
}

/// The current held review is an actor observation, not merely the modal's
/// remembered AppID, turn or previous failure.
fn current_held_review(state: &client::State, scope: client::LaunchScope) -> Option<&CloudReport> {
    let report = state.cloud.get(&scope.app_id)?;
    (state.launch_scope == Some(scope)
        && state.matches_applied_launch_outcome(&scope, &client::LaunchOutcome::HeldCloudReview)
        && verified_origin(state, report) == Some(Some(scope)))
    .then_some(report)
}

/// Prefer State's live report when it carries the exact same held review
/// receipt, so a late cross-volume restore-space update does not ping-pong
/// against Library's initially captured hold snapshot.
fn live_held_report(
    state: &client::State,
    scope: client::LaunchScope,
    fallback: CloudReport,
) -> CloudReport {
    current_held_review(state, scope)
        .filter(|live| same_live_report(live, &fallback))
        .cloned()
        .unwrap_or(fallback)
}

/// A same-app terminal launch failure is not the old held offer or a
/// confirmation of its independently pending choice. A real normal choice
/// can advance to a new Cloud turn; keep that watch only with the actor's
/// exact ticket/accepted-turn binding. Otherwise retire presentation only,
/// not the ticket or the actor's pending work.
fn held_review_displaced_by_failure(
    state: &client::State, origin: client::LaunchScope, report: &CloudReport,
    watch: Option<&ChoiceWatch>,
) -> bool {
    let (Some(current), Some(outcome @ client::LaunchOutcome::CloudFailed(_))) =
        (state.launch_scope, state.launch_outcome.as_ref()) else { return false; };
    if current.owner != origin.owner || current.login_epoch != origin.login_epoch
        || current.app_id != origin.app_id || current.turn < origin.turn
        || !state.matches_applied_launch_outcome(&current, outcome)
    { return false; }
    // CloudFailed is not a new reviewed holder and AppID alone cannot bind it
    // to this watch. A receipt on the exact accepted Cloud turn can.
    !watch.is_some_and(|watch| watch.ticket.origin() == Some(origin)
        && watch.ticket.matches_review_report(report)
        && state.cloud_choice_accepted(&watch.ticket,
            Some(client::LaunchScope { phase: client::LaunchPhase::Cloud, ..current }), watch.bypass))
}

/// The report capability and its exact origin must come from the current actor.
pub(crate) fn verified_origin(state: &client::State, report: &CloudReport) -> Option<Option<client::LaunchScope>> {
    if state.steam_id == 0 || state.launch_epoch == 0 || !crate::offline_ui::cloud_live(state) { return None; }
    let token = report.review.as_ref()?;
    let (issued, origin) = state.cloud_review_origins.get(&report.app_id)?;
    if !Arc::ptr_eq(token, issued) || !state.cloud.get(&report.app_id).is_some_and(|r| same_live_report(report, r)) {
        return None;
    }
    if let Some(scope) = origin {
        if scope.owner != state.steam_id || scope.login_epoch != state.launch_epoch
            || scope.app_id != report.app_id || scope.phase != client::LaunchPhase::Cloud { return None; }
    }
    Some(*origin)
}

/// A read receipt is separate from the preceding choice/admission receipt.
#[derive(Clone)]
struct HeldRefresh {
    source: client::CloudReportSource,
    request: u64,
    scope: client::LaunchScope,
    began: std::time::Instant,
    outcome: Option<client::HeldCloudCheckOutcome>,
}

impl HeldRefresh {
    fn replacement<'a>(&self, state: &'a client::State, old: &CloudReport,
        scope: client::LaunchScope) -> Option<&'a CloudReport> {
        if self.outcome.is_some() || scope != self.scope { return None; }
        let (_, report) = current_manual_retry_report(state, &self.source, self.request)?;
        (!same_live_report(old, report) && report_ready(report)
            && current_held_review(state, scope).is_some_and(|live| same_live_report(live, report)))
            .then_some(report)
    }
    fn pending(&self) -> bool { self.outcome.is_none() }
    fn clean(&self) -> bool { self.outcome == Some(client::HeldCloudCheckOutcome::NoConflict) }
    fn failed(&self) -> bool { self.outcome.is_some() && !self.clean() }
    fn observe_outcome(&mut self, state: &client::State, old: &CloudReport) -> bool {
        let current = old.review.as_ref().and_then(|review|
            state.held_cloud_check_outcome(&self.source, self.scope, review, self.request));
        if self.clean() && (current != Some(client::HeldCloudCheckOutcome::NoConflict)
            || !self.source.still_current()) {
            self.outcome=Some(client::HeldCloudCheckOutcome::Unavailable);
            return true;
        }
        if self.outcome.is_some() { return false; }
        let Some(outcome) = current else {
            return false;
        };
        // A disappeared/replaced installed source cannot present even a
        // previously valid no-conflict observation as current.
        self.outcome = Some(if outcome == client::HeldCloudCheckOutcome::NoConflict
            && !self.source.still_current() { client::HeldCloudCheckOutcome::Unavailable } else { outcome });
        true
    }
    fn note_at(&self, now: std::time::Instant) -> &'static str {
        if self.clean() {
            t!("No conflicts found on recheck. The previous comparison is stale; this check did not sync saves. Cancel and start again.")
        } else if self.failed() {
            recheck_unconfirmed_note()
        } else {
            recheck_wait_note(now.saturating_duration_since(self.began))
        }
    }
}

// A scoped recheck reads both versions. Neither a queued request nor Steam's
// slow reply is evidence that an earlier choice is being applied.
fn recheck_wait_note(elapsed: std::time::Duration) -> &'static str {
    if elapsed >= std::time::Duration::from_secs(15) {
        t!("Waiting for Steam to report the result. Do not submit again.")
    } else {
        t!("Checking pending cloud saves…")
    }
}

fn recheck_unconfirmed_note() -> &'static str {
    t!("Check the connection, then recheck both saves or cancel. Rechecking does not overwrite either copy.")
}

/// Ticket admission, cancellation admission and completion are separate.
#[derive(Clone)]
pub(crate) struct ChoiceWatch {
    pub(crate) ticket: client::CloudChoiceTicket,
    status: Option<client::CloudChoiceStatus>,
    since: std::time::Instant,
    cancelling: Option<std::time::Instant>,
    cancel_not_sent: bool,
    // State retains only the last receipt, not an attempt ID. Once a cancellation
    // is rejected, another one on this ticket cannot be tracked unambiguously.
    cancel_rejected: bool,
    irrevocable: bool,
    admitted:bool,
    bypass:bool,
    backgrounded: bool,
    held_retry: Option<HeldRefresh>,
}
impl ChoiceWatch {
    pub(crate) fn new(ticket: client::CloudChoiceTicket) -> Self {
        Self { ticket, status: None, since: std::time::Instant::now(), cancelling: None,
            cancel_not_sent: false, cancel_rejected: false, irrevocable: false,admitted:false,bypass:false,
            backgrounded: false, held_retry: None }
    }
    pub(crate) fn current(&self, state: &client::State) -> bool {
        self.ticket.owner() == state.steam_id && self.ticket.epoch() == state.launch_epoch
            && crate::offline_ui::cloud_live(state)
    }
    pub(crate) fn new_bypass(ticket:client::CloudChoiceTicket)->Self{
        let mut watch=Self::new(ticket);watch.bypass=true;watch
    }
    pub(crate) fn admitted(&self)->bool{self.admitted}
    pub(crate) fn admitted_for(&self,scope:client::LaunchScope,report:&CloudReport)->bool{
        self.admitted&&self.ticket.origin()==Some(scope)&&self.ticket.matches_review_report(report)
    }
    pub(crate) fn accepted_successor(&self, state: &client::State, origin: client::LaunchScope,
        old: &CloudReport,
    ) -> Option<client::LaunchScope> {
        let next = state.launch_scope?;
        (!self.bypass && self.current(state) && self.ticket.origin() == Some(origin)
            && self.ticket.matches_review_report(old)
            && state.cloud_choice_accepted(&self.ticket, Some(next), false)).then_some(next)
    }

    pub(crate) fn bypass_mode(&self)->bool{self.bypass}
    pub(crate) fn bypass_admitted(&self)->bool{self.bypass&&self.admitted}
    pub(crate) fn terminal(&self)->bool{self.finished()||self.failed()}
    pub(crate) fn observe(&mut self, state: &client::State) {
        if !self.current(state)||self.terminal(){return;}
        if let Some((ticket, status)) = state.cloud_choice_receipts.get(&self.ticket.request_id()) {
            if ticket != &self.ticket || self.status.as_ref() == Some(status) { return; }
            use client::CloudChoiceStatus::*;
            // A normal held choice begins a new Cloud turn; a bypass retains
            // the original turn and manual sync has no launch origin. The
            // actor/State receipt binds that exact turn to this exact ticket.
            if matches!(status,Accepted{scope} if !state.cloud_choice_accepted(&self.ticket,*scope,self.bypass)){return;}
            if self.irrevocable&&matches!(status,Accepted{..}|CancelRejected(_)|Cancelled){return;}
            if matches!(status,Accepted{..}|Irrevocable|Completed{..}|Cancelled){self.admitted=true;}
            if matches!(status, Irrevocable) { self.irrevocable = true; }
            if matches!(status, CancelRejected(_)) { self.cancel_rejected = true; }
            if matches!(status, CancelRejected(_) | Irrevocable | Rejected(_) | Failed(_) | Completed { .. } | Cancelled) {
                self.cancelling = None;
            }
            self.cancel_not_sent = false;
            self.status = Some(status.clone());
        }
    }
    pub(crate) fn finished(&self) -> bool {
        matches!(self.status, Some(client::CloudChoiceStatus::Cancelled | client::CloudChoiceStatus::Completed { .. }))
    }
    pub(crate) fn failed(&self) -> bool {
        matches!(self.status, Some(client::CloudChoiceStatus::Rejected(_) | client::CloudChoiceStatus::Failed(_)))
    }
    pub(crate) fn close_only(&self) -> bool { self.cancel_rejected || self.irrevocable || self.failed() }

    // A shared presentation can see the refusal first. Import only cancellation
    // state on this exact capability, never replace a newer local receipt or
    // reintroduce pending cancellation after the first definite refusal.
    fn sync_cancel_from(&mut self, shared: &Self) -> bool {
        if self.ticket != shared.ticket || self.terminal() || self.close_only() { return false; }
        if shared.cancel_rejected {
            self.cancel_rejected = true;
            self.cancelling = None;
        } else if self.cancelling.is_none() && shared.cancelling.is_some() {
            self.cancelling = shared.cancelling;
        } else {
            return false;
        }
        self.cancel_not_sent = false;
        true
    }

    pub(crate) fn dismiss_presentation(&mut self) {
        if self.close_only() { self.backgrounded = true; }
    }

    pub(crate) fn is_backgrounded(&self) -> bool { self.backgrounded }

    pub(crate) fn rejected_before_admission(&self) -> bool {
        !self.admitted && matches!(self.status, Some(client::CloudChoiceStatus::Rejected(_)))
    }

    fn can_return_to_manual_review(&self, state: &client::State, report: &CloudReport) -> bool {
        self.rejected_before_admission() && self.current(state) && self.ticket.origin().is_none()
            && self.ticket.matches_review_report(report) && verified_origin(state, report) == Some(None)
            && !state.cloud_syncing.contains(&report.app_id)
            && state.playing != Some(report.app_id) && state.launching != Some(report.app_id)
    }
    pub(crate) fn can_cancel(&self) -> bool { !self.close_only() && self.cancelling.is_none() && !self.finished() }
    pub(crate) fn requested_cancel(&mut self, sent: bool) {
        self.cancel_not_sent = !sent;
        if sent { self.cancelling = Some(std::time::Instant::now()); }
    }
    /// Return true to dismiss only the presentation. The real sender is lazy:
    /// close and pending paths can never enqueue a second cancellation.
    fn close_or_request_cancel(&mut self, send: impl FnOnce(&client::CloudChoiceTicket) -> bool) -> bool {
        if self.close_only() { return true; }
        if self.can_cancel() {
            let sent = send(&self.ticket);
            self.requested_cancel(sent);
        }
        false
    }

    pub(crate) fn cancel_label(&self) -> &'static str {
        if self.failed() { t!("Close") }
        else if self.close_only() { t!("Close, continue in background") }
        else if self.cancelling.is_some() { t!("Cancelling…") }
        else { t!("Cancel") }
    }
    pub(crate) fn note(&self) -> &'static str {
        use client::CloudChoiceStatus::*;
        if let Some(retry) = &self.held_retry { return retry.note_at(std::time::Instant::now()); }
        if self.cancel_not_sent { t!("Cancellation could not be sent. The previous operation has not been confirmed cancelled.") }
        else if let Some(at) = self.cancelling {
            if at.elapsed() >= std::time::Duration::from_secs(15) {
                t!("Cancellation has not been confirmed. The operation may still be running.")
            } else { t!("Waiting for cancellation confirmation…") }
        } else if self.cancel_rejected && !self.terminal() && !self.irrevocable {
            t!("Cancellation was rejected. Waiting for the operation result.")
        } else {
            match &self.status {
                Some(Rejected(_)) => t!("The request was rejected. Review the latest saves before choosing again."),
                Some(Failed(reason)) => issue_reason(client::cloud::CloudIssue::from_choice_failure(reason)),
                Some(CancelRejected(_)) => t!("Cancellation was rejected. Waiting for the operation result."),
                Some(Irrevocable) => t!("This operation can no longer be cancelled. It can continue in the background."),
                Some(Accepted { .. }) => t!("Steam Cloud is processing your choice…"),
                Some(Cancelled) => t!("Cancelled"),
                Some(Completed { continued_launch: true }) => t!("Launch continuation accepted"),
                Some(Completed { continued_launch: false }) => t!("Cloud choice completed"),
                None if self.since.elapsed() >= std::time::Duration::from_secs(15) =>
                    t!("Still waiting for confirmation. Do not submit the same choice again."),
                None => t!("Waiting for Steam Cloud to accept your choice…"),
            }
        }
    }
}

/// In-flight resolution state kept open inside the modal until the sync RPC
/// completes, fails (offering inline retry), or refreshes on concurrent change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvingState {
    pub action: ConflictAction,
    pub error: Option<String>,
}

// A new review in the same frame may have the same owner/app and allocator
// address. A process-local visit distinguishes it without storing save data.
static REVIEW_VISITS: AtomicU64 = AtomicU64::new(1);

/// Reading position belongs to the displayed comparison, not to an action or a
/// write receipt. Only a same-session, independently admitted refresh feeds it.
#[derive(Clone, Default)]
struct ReviewReading {
    first_visible: Option<String>,
    reveal: Option<String>,
    changed: BTreeSet<String>,
    layout: Option<(bool, u32, u32, u32)>,
}

impl ReviewReading {
    fn reflow(&mut self, compact: bool, width: f32, scale: f32, prefix_h: f32) {
        let geometry = (compact, width.to_bits(), scale.to_bits(), prefix_h.to_bits());
        if self.layout.replace(geometry).is_some_and(|old| old != geometry) && self.reveal.is_none() {
            self.reveal = self.first_visible.clone();
        }
    }

    fn replace_rows(&mut self, old: &CloudReport, next: &CloudReport) {
        let previous: BTreeMap<_, _> = old.conflicts.iter().map(|c| (c.name.as_str(), c)).collect();
        let current: BTreeSet<_> = next.conflicts.iter().map(|c| c.name.as_str()).collect();
        let old_cloud: BTreeMap<_, _> = old.files.iter().map(|f| (f.name.as_str(), (f.raw.as_str(),f.size_reported))).collect();
        let new_cloud: BTreeMap<_, _> = next.files.iter().map(|f| (f.name.as_str(), (f.raw.as_str(),f.size_reported))).collect();
        let changed: BTreeSet<_> = next.conflicts.iter().filter(|c| {
            let key = c.name.as_str();
            previous.get(key).is_none_or(|old| {
                (old.local_time, old.local_size, old.cloud_time, old.cloud_size)
                    != (c.local_time, c.local_size, c.cloud_time, c.cloud_size)
            }) || old_cloud.get(key) != new_cloud.get(key)
        }).map(|c| c.name.clone()).collect();

        // With no row-level metadata change, the actor's review_changed
        // is evidence for the report, not enough to name a particular file.
        let changed_without_row = next.review_changed && changed.is_empty()
            && !same_live_report(old, next);
        let visible = self.reveal.as_deref().or(self.first_visible.as_deref());
        let retained = visible.filter(|name| current.contains(*name));
        let nearby = || {
            let removed = old.conflicts.iter().position(|c| Some(c.name.as_str()) == visible)?;
            old.conflicts[removed + 1..].iter().chain(old.conflicts[..removed].iter().rev())
                .find(|c| current.contains(c.name.as_str()))
                .map(|c| c.name.as_str())
        };
        // A changed row is a read-only emphasis, never the controller's
        // affirmative focus. For a reorder retain the same file, not its index.
        let reveal = retained.filter(|name| changed.contains(*name))
            .or_else(|| next.conflicts.iter().find(|c| changed.contains(c.name.as_str()))
                .map(|c| c.name.as_str()))
            .or(retained)
            .or_else(nearby)
            .or_else(|| changed_without_row.then(|| next.conflicts.first()).flatten().map(|c| c.name.as_str()));
        self.reveal = reveal.map(str::to_owned);
        if self.first_visible.as_deref().is_some_and(|name| !current.contains(name)) {
            self.first_visible = None;
        }
        self.changed = changed;
    }
}

/// Active conflict review state for a single observed cloud receipt.
#[derive(Clone)]
pub(crate) struct ReviewSession {
    pub owner: SteamId,
    pub app_id: AppId,
    pub install_dir: PathBuf,
    pub report: CloudReport,
    pub held_launch: Option<client::LaunchArgs>,
    pub drive: DriveLocation,
    pub focused: ConflictAction,
    pub resolving: Option<ResolvingState>,
    login_epoch: u64,
    origin: Option<client::LaunchScope>,
    watch: Option<ChoiceWatch>,
    hold_cancel: Option<std::time::Instant>,
    // The timeout changes only the foreground affordance, never the actor
    // outcome or the outstanding cancellation timestamp.
    hold_cancel_back_ready: bool,
    hold_cancel_failed: bool,
    hold_cancel_rejected: bool,
    opened_frame: u64,
    last_presented_frame: Option<u64>,
    last_input_scope: Option<(u64, SteamId, u64)>,
    last_layout_scope: Option<Id>,
    presentation_visit: u64,
    reading: ReviewReading,
    confirm_latched: bool,
    last_confirm_frame: Option<u64>,
    continue_focused: bool,
    pending_source: Option<ConflictAction>,
    source_revision: u64,
    pointer_held: bool,
    held_copy: Option<client::CloudReportSource>,
    manual_copy: Option<(client::CloudReportSource, u64, Option<u64>)>,
    manual_retry: Option<(u64, std::time::Instant)>,
    legacy_manual_check: Option<(Option<u64>, std::time::Instant)>,
    manual_retry_unsent: bool,
    held_retry: Option<HeldRefresh>,
    family_block: Option<crate::builtin::library::FamilyLaunchBlock>,
    family_block_reason: Option<&'static str>,
}

impl ReviewSession {
    pub(crate) fn open(
        owner: SteamId,
        app_id: AppId,
        install_dir: PathBuf,
        report: CloudReport,
        held_launch: Option<client::LaunchArgs>,
        drive: DriveLocation,
        frame: u64,
    ) -> Self {
        Self {
            owner,
            app_id,
            install_dir,
            report,
            held_launch,
            drive,
            // Safe non-destructive default focus.
            focused: ConflictAction::Cancel,
            resolving: None,
            login_epoch: 0, origin: None, watch: None,
            hold_cancel: None, hold_cancel_back_ready: false,
            hold_cancel_failed: false, hold_cancel_rejected: false,
            opened_frame: frame,
            last_presented_frame: None,
            last_input_scope: None,
            last_layout_scope: None,
            presentation_visit: REVIEW_VISITS.fetch_add(1, Ordering::Relaxed),
            reading: ReviewReading::default(),
            confirm_latched: false,
            last_confirm_frame: None,
            continue_focused: false,
            pending_source: None,
            source_revision: 0,
            pointer_held: false,
            held_copy: None,
            manual_copy: None,
            manual_retry: None,
            legacy_manual_check: None,
            manual_retry_unsent: false,
            held_retry: None,
            family_block: None,
            family_block_reason: None,
        }
    }

    fn held_copy_current(&self, resolved: Option<&std::path::Path>, drive: DriveLocation) -> bool {
        self.held_copy.as_ref().is_some_and(|source|
            source.install_dir() == self.install_dir.as_path() && resolved == Some(source.install_dir())
                && drive == self.drive && source.still_current())
    }

    pub(crate) fn same_receipt(&self, owner: SteamId, app_id: AppId, report: &CloudReport) -> bool {
        self.owner == owner && self.app_id == app_id && report.app_id == app_id
            && same_live_report(&self.report, report)
    }

    /// An ordinary Back from a held offer cancels this exact live review.
    /// A submitted choice instead keeps its existing independent cancel ticket.
    fn held_cancel_scope(&self, state: &client::State) -> Option<client::LaunchScope> {
        let origin = self.origin?;
        let report = current_held_review(state, origin)?;
        (self.login_epoch == state.launch_epoch && self.same_receipt(state.steam_id, origin.app_id, report))
            .then_some(origin)
    }

    fn displaced_by_held_review(&self, state: &client::State) -> bool {
        let Some(old) = self.origin else { return false };
        if held_review_displaced_by_failure(state, old, &self.report, self.watch.as_ref()) {
            return true;
        }
        // A rejected cancel is not an in-flight operation. Keep the failure
        // and Cancel only while this exact offer is still the actor's offer.
        if self.hold_cancel_rejected && self.watch.is_none() && self.hold_cancel.is_none()
            && self.held_cancel_scope(state).is_none()
        {
            return true;
        }
        // A distinct verified turn retires the presentation, not an old
        // receipt. Same-turn in-flight choice/cancel still owns its reply.
        state.launch_scope.is_some_and(|current|
            !old.same_turn(&current) && current_held_review(state, current).is_some()
                && !self.watch.as_ref().is_some_and(|watch|
                    watch.accepted_successor(state, old, &self.report) == Some(current)))
    }

    pub(crate) fn summary(&self) -> ConflictSummary {
        ConflictSummary::from_report(&self.report, self.drive)
    }

    fn held_cancel_is_late(&self, now: std::time::Instant) -> bool {
        self.hold_cancel.is_some_and(|sent|
            now.saturating_duration_since(sent) >= std::time::Duration::from_secs(15))
    }

    fn held_cancel_background_ready(&self) -> bool {
        self.watch.is_none() && self.hold_cancel.is_some() && self.hold_cancel_back_ready
    }

    fn observe_held_cancel_timeout(&mut self, state: &client::State, now: std::time::Instant, frame: u64) {
        let ready = self.watch.is_none() && self.held_cancel_is_late(now)
            && self.held_cancel_scope(state).is_some_and(|scope| state.cloud_hold_cancel_rejected != Some(scope));
        if self.hold_cancel_back_ready != ready {
            self.hold_cancel_back_ready = ready;
            self.pending_source = None;
            self.source_revision = self.source_revision.wrapping_add(1);
            self.reset_focus();
            // A new footer must not adopt an earlier A/down. A fresh owned
            // physical Back may still leave this same foreground review.
            self.last_confirm_frame = Some(frame);
        }
    }

    fn request_original_held_cancel(&mut self, state: &mut client::State, now: std::time::Instant,
        send: impl FnOnce(client::LaunchScope) -> bool) -> bool {
        // A still-pending cancellation is never re-enqueued.
        if self.hold_cancel.is_some() { return true; }
        let Some(scope) = self.held_cancel_scope(state) else { return false; };
        state.clear_cloud_hold_cancel_rejected(&scope);
        self.hold_cancel_rejected = false;
        let sent = send(scope);
        self.hold_cancel_failed = !sent;
        if sent {
            self.hold_cancel = Some(now);
            self.hold_cancel_back_ready = false;
        }
        true
    }

    fn cancel_label(&self) -> &'static str {
        if self.held_cancel_background_ready() { t!("Back") }
        else if self.hold_cancel.is_some() { t!("Cancelling…") }
        else if self.active_held_retry().is_some_and(HeldRefresh::clean) { t!("Cancel") }
        else if let Some(watch) = &self.watch {
            if watch.rejected_before_admission() && self.origin.is_none() { t!("Back to review") }
            else if watch.failed() && !watch.admitted() && self.origin.is_some() { t!("Cancel") }
            else { watch.cancel_label() }
        }
        else { t!("Cancel") }
    }
    pub(crate) fn actions(&self) -> Vec<ConflictAction> {
        if self.hold_cancel.is_some(){return vec![ConflictAction::Cancel];}
        if self.active_held_retry().is_some_and(|retry| retry.pending() || retry.clean()) {
            return vec![ConflictAction::Cancel];
        }
        if let Some(watch) = &self.watch {
            return if watch.failed() { vec![ConflictAction::Cancel, ConflictAction::CheckAgain] }
                else { vec![ConflictAction::Cancel] };
        }
        if self.hold_cancel.is_some() { return vec![ConflictAction::Cancel]; }
        if let Some(res) = &self.resolving {
            let mut out = vec![ConflictAction::Cancel];
            // An error is not a fresh overwrite receipt. The only retry we
            // offer is a read-only check; its result needs a new decision.
            if res.error.is_some() && report_ready(&self.report) {
                out.push(ConflictAction::CheckAgain);
            }
            return out;
        }
        // A rejected read enqueue is not a renewed comparison. This also
        // covers rechecks initiated from a shortage or an absent cloud copy
        // before any choice/watch exists.
        if self.manual_retry_unsent {
            return if report_ready(&self.report) {
                vec![ConflictAction::Cancel, ConflictAction::CheckAgain]
            } else { vec![ConflictAction::Cancel] };
        }
        let held = self.held_launch.is_some();
        let restorable = crate::offline_ui::can_restore_cloud(&self.report);
        let mut out: Vec<ConflictAction> = available_actions(restorable, held)
            .into_iter()
            .filter(|action| action_allowed(*action, &self.report, held))
            .collect();
        // A confirmed remote copy does not imply the target volume was measured.
        // Offer the existing read-only check without changing any write/launch gate.
        let proven_space = matches!(self.report.restore_space(),
            Some(model::RestoreSpace::Measured { required, available }) if available >= required);
        if (!restorable || !proven_space)
            && action_allowed(ConflictAction::CheckAgain, &self.report, held) {
            out.push(ConflictAction::CheckAgain);
        }
        if self.family_block.is_some() {
            out.retain(|action| *action==ConflictAction::Cancel || *action==ConflictAction::CheckAgain);
            if self.origin.is_some() && report_ready(&self.report) && !out.contains(&ConflictAction::CheckAgain) {
                out.push(ConflictAction::CheckAgain);
            }
        }
        if !out.contains(&ConflictAction::Cancel) {
            out.insert(0, ConflictAction::Cancel);
        }
        out
    }

    fn observe_family_block(
        &mut self,
        block: Option<crate::builtin::library::FamilyLaunchBlock>,
        reason: Option<&'static str>,
        frame: u64,
    ) {
        let reason = block.map(|_| reason.unwrap_or_else(|| t!("Copy availability unknown")));
        if self.family_block != block || self.family_block_reason != reason {
            self.family_block = block;
            self.family_block_reason = reason;
            // Acquisition, release, and projected-reason changes retire staged
            // choice, old focus, held confirmation and pointer identity. No automatic action.
            self.source_revision = self.source_revision.wrapping_add(1);
            self.reset_controls(frame);
        }
    }

    fn observe_family_state(
        &mut self,
        state: &client::State,
        frame: u64,
    ) -> Option<crate::builtin::library::FamilyLaunchBlock> {
        let block = crate::builtin::library::family_cloud_resume_block(state, self.origin);
        let reason = block.map(|b| b.final_launch_reason(state, self.app_id));
        self.observe_family_block(block, reason, frame);
        block
    }

    fn family_block_note(&self) -> Option<&'static str> {
        self.family_block.map(|_| {
            self.family_block_reason
                .unwrap_or_else(|| t!("Copy availability unknown"))
        })
    }

    pub(crate) fn begin_resolving(&mut self, action: ConflictAction) {
        self.resolving = Some(ResolvingState { action, error: None });
        self.pending_source = None;
        self.reset_focus();
    }

    /// Only a successful channel send starts a new manual read. A refused
    /// send is not a receipt and cannot clear an existing failure or choice gate.
    fn record_manual_retry_enqueue(&mut self, request: Option<u64>, now: std::time::Instant, frame: u64) {
        if let Some(request) = request {
            self.manual_retry_unsent = false;
            self.watch = None;
            self.begin_resolving(ConflictAction::CheckAgain);
            self.manual_retry = Some((request, now));
        } else {
            self.manual_retry_unsent = true;
            self.reset_controls(frame);
        }
    }

    fn start_legacy_manual_check(&mut self, state: &client::State, now: std::time::Instant, frame: u64) {
        let floor = state.cloud_readout_stamp(self.app_id).map(|stamp| stamp.turn);
        self.begin_resolving(ConflictAction::CheckAgain);
        self.legacy_manual_check = Some((floor, now));
        self.reset_controls(frame);
    }

    /// A token-less clean/error result is allowed to settle only this legacy
    /// read, not a held launch, a typed manual read or an old cached report.
    fn finish_legacy_manual_check(&mut self, state: &client::State, now: std::time::Instant,
        frame: u64,
    ) -> bool {
        let Some((floor, began)) = self.legacy_manual_check else { return false; };
        if self.origin.is_some() || self.manual_copy.is_some()
            || self.owner != state.steam_id || self.login_epoch != state.launch_epoch
            || !crate::offline_ui::cloud_live(state) || state.cloud_syncing.contains(&self.app_id)
        {
            return false;
        }
        let new_read = state.cloud_readout_stamp(self.app_id)
            .is_some_and(|stamp| floor.is_none_or(|old| old != stamp.turn));
        if !new_read {
            if now.saturating_duration_since(began) >= std::time::Duration::from_secs(10) {
                self.legacy_manual_check = None;
                self.finish_manual_recheck_unconfirmed(frame, false);
            }
            return false;
        }
        let Some(report) = state.cloud.get(&self.app_id) else { return false; };
        if report_ready(report) {
            if verified_origin(state, report) != Some(None) { return false; }
            self.legacy_manual_check = None;
            self.resolving = None;
            self.replace_presented_report(report.clone(), frame);
            return false;
        }
        if report.review.is_some() { return false; }
        self.legacy_manual_check = None;
        if report.errors.is_empty() && report.conflicts.is_empty() && !report.review_changed && report.finished != 0 {
            return true;
        }
        let issue = client::cloud::CloudIssue::from_report(report).map(issue_reason)
            .unwrap_or(t!("Check the connection, then recheck both saves or cancel. Rechecking does not overwrite either copy."));
        if let Some(res) = self.resolving.as_mut() { res.error = Some(issue.into()); }
        self.reset_controls(frame);
        false
    }

    fn replace_choice_report(&mut self, origin: Option<client::LaunchScope>, report: CloudReport, frame: u64) {
        self.origin = origin;
        self.watch = None;
        self.resolving = None;
        self.hold_cancel = None;
        self.hold_cancel_failed = false;
        self.hold_cancel_rejected = false;
        self.held_retry = None;
        self.replace_presented_report(report, frame);
    }

    fn recheck_notice(&self, now: std::time::Instant) -> Option<(&'static str, bool)> {
        if self.manual_retry_unsent {
            Some((t!("The request could not be sent. Recheck the saves before submitting again."), true))
        } else if let Some(retry) = self.active_held_retry() {
            Some((retry.note_at(now), retry.failed()))
        } else {
            self.manual_retry.map(|(_, began)| began)
                .or_else(|| self.legacy_manual_check.map(|(_, began)| began))
                .map(|began| (recheck_wait_note(now.saturating_duration_since(began)), false))
        }
    }

    fn finish_manual_recheck_unconfirmed(&mut self, frame: u64, rejected: bool) {
        self.manual_retry = None;
        self.manual_retry_unsent = false;
        if let Some(resolving) = self.resolving.as_mut() {
            let reason = if rejected {
                recheck_unconfirmed_note()
            } else {
                issue_reason(client::cloud::CloudIssue::Timeout)
            };
            resolving.error = Some(reason.into());
        }
        self.reset_controls(frame);
    }

    fn active_held_retry(&self) -> Option<&HeldRefresh> {
        self.watch.as_ref().and_then(|watch| watch.held_retry.as_ref()).or(self.held_retry.as_ref())
    }

    fn record_held_retry(&mut self, retry: Option<HeldRefresh>, frame: u64) {
        self.manual_retry_unsent = retry.is_none();
        if let Some(retry) = retry {
            self.begin_resolving(ConflictAction::CheckAgain);
            if let Some(watch) = self.watch.as_mut() {
                watch.held_retry = Some(retry);
            } else {
                self.held_retry = Some(retry);
            }
        }
        self.reset_controls(frame);
    }

    fn presentation_identity(&self, page_visit: u64, live_owner: SteamId,
        live_epoch: u64, card: Rect, scale: f32, active: bool) -> Id {
        // The manual source is already exact-equated by open_manual_scoped
        // and independently revalidated by manual_copy_current. Its read
        // generation and visit identify the capability without hashing paths.
        let copy = self.manual_copy.as_ref().map(|(_, read, visit)| (*read, *visit));
        let receipt = self.report.review.as_ref().map(|r| Arc::as_ptr(r) as usize);
        Id::new(("cloud-review-d01", self.presentation_visit, self.opened_frame,
            self.owner, self.login_epoch, self.app_id, live_owner, live_epoch, page_visit))
            .with((self.held_launch.is_some(), self.origin, receipt, copy,
                self.watch.is_some(), self.resolving.is_some(), self.hold_cancel.is_some(),
                self.held_cancel_background_ready(), self.manual_retry.as_ref().map(|(read, _)| *read), active))
            .with(self.active_held_retry().map(|r| (r.request, r.pending(), r.clean())))
            .with(self.family_block.map(|b| match b {
                crate::builtin::library::FamilyLaunchBlock::AllCopiesInUse => 1u8,
                crate::builtin::library::FamilyLaunchBlock::PreferredLenderBusy => 2u8,
            }))
            .with(self.family_block_reason)
            .with((card.left().to_bits(), card.top().to_bits(), card.width().to_bits(),
                card.height().to_bits(), scale.to_bits()))
            // Pixels-per-point/text scale can change while logical card
            // bounds stay identical. Retire the entrance/press proof too,
            // not just the staged source and its pointer revision.
            .with(self.last_layout_scope)
    }

    fn observe_layout_scope(&mut self, viewport: Rect, s: f32, text_s: f32, ppp: f32, frame: u64) {
        let scope = Id::new((viewport.left().to_bits(), viewport.top().to_bits(),
            viewport.right().to_bits(), viewport.bottom().to_bits(), s.to_bits(),
            text_s.to_bits(), ppp.to_bits()));
        if self.last_layout_scope.replace(scope).is_some_and(|old| old != scope) {
            // A source staged under another size cannot be confirmed by the
            // first press at the new size. Reading and owned Back still work.
            self.pending_source = None;
            self.reset_focus();
            self.source_revision = self.source_revision.wrapping_add(1);
            self.last_confirm_frame = Some(frame);
        }
    }

    fn reading_id(&self) -> Id {
        // This state can survive a receipt renewal or action-arming reset.
        // A new visit/account/copy/holder still gets a new ReviewSession.
        Id::new(("cloud-review-comparison", self.presentation_visit, self.owner, self.login_epoch, self.app_id))
    }

    fn replace_presented_report(&mut self, report: CloudReport, frame: u64) {
        self.reading.replace_rows(&self.report, &report);
        self.report = report;
        // Even an in-place report refresh on the same render frame and
        // token must retire the old down contact before its release.
        self.source_revision = self.source_revision.wrapping_add(1);
        self.reset_controls(frame);
    }

    fn refresh_presented_capacity(&mut self, current: &CloudReport, frame: u64) {
        // The capacity receipt is advisory and may change without changing
        // the compared rows. Do not rotate other readers' review identity.
        if restore_space_changed(self.report.restore_space(), current.restore_space()) {
            self.replace_presented_report(current.clone(), frame);
        }
    }

    /// A passive read can renew an open manual review only for this exact
    /// account, installed copy and view. Explicit retry receipts belong to
    /// their own request, not this passive path.
    fn refresh_current_manual_report(&mut self, state: &client::State, frame: u64) {
        if self.owner != state.steam_id || self.login_epoch == 0 || self.login_epoch != state.launch_epoch
            || self.origin.is_some() || self.held_launch.is_some() || self.resolving.is_some()
            || self.watch.is_some() || self.manual_retry.is_some()
        {
            return;
        }
        let Some((source, read, _)) = self.manual_copy.as_mut() else { return; };
        if source.app_id() != self.app_id || source.install_dir() != self.install_dir.as_path()
            || !source.still_current()
        {
            return;
        }
        let next = state.cloud_unrequested_read_after(source, *read).unwrap_or(*read);
        let Some(report) = state.cloud_report_for(source, next)
            .filter(|r| verified_origin(state, r) == Some(None))
        else { return; };
        let renewed = next != *read || !same_live_report(&self.report, report);
        if renewed || restore_space_changed(self.report.restore_space(), report.restore_space()) {
            *read = next;
            // Only a newly verified comparison, never a capacity-only update,
            // can supersede a prior unconfirmed recheck of this installed copy.
            if renewed { self.manual_retry_unsent = false; }
            self.replace_presented_report(report.clone(), frame);
        }
    }

    // egui can synthesize clicked() from the compatibility PointerUp even
    // when the native contact was cancelled. Rotate before registering hits:
    // an up delivered on a later frame must not find its old control either.
    fn observe_pointer_projection(&mut self, events: &[egui::Event]) -> bool {
        let projection = super::input::primary_projection(events, self.pointer_held);
        self.pointer_held = projection.held_after;
        if projection.retired.is_some() {
            self.source_revision = self.source_revision.wrapping_add(1);
            return false;
        }
        true
    }

    fn pointer_control_id(&self, presentation: Id, control: ReviewControl, rect: Rect) -> Id {
        // Continue cannot reuse a down gesture after a different (or
        // re-staged) source choice, even if every control stays put.
        presentation.with((
            control, self.source_revision, self.selected_source(),
            rect.left().to_bits(), rect.top().to_bits(), rect.right().to_bits(), rect.bottom().to_bits(),
        ))
    }

    pub(crate) fn armed(&self, frame: u64) -> bool {
        frame > self.opened_frame
    }

    /// Whether an explicit action may be applied without silently dropping or
    /// auto-resolving any conflict.
    pub(crate) fn can_apply(&self, action: ConflictAction) -> bool {
        if self.family_block.is_some() && matches!(action,
            ConflictAction::KeepLocalUpload | ConflictAction::UseCloudWithBackup | ConflictAction::PlayWithoutSyncing) {
            return false;
        }
        // No unscoped legacy launch: only a current holder with exact owner,
        // login epoch, app and Cloud phase may attempt the actor admission.
        if action == ConflictAction::PlayWithoutSyncing && !self.origin.is_some_and(|scope|
            scope.owner==self.owner&&scope.login_epoch==self.login_epoch&&self.login_epoch!=0
                &&scope.app_id==self.app_id&&scope.turn!=0&&scope.phase==client::LaunchPhase::Cloud){return false;}
        self.actions().contains(&action) && (action == ConflictAction::CheckAgain && self.watch.as_ref().is_some_and(ChoiceWatch::failed)
            || action_allowed(action, &self.report, self.held_launch.is_some()))
    }

    fn admits_dispatch(&self, action: ConflictAction, owner: SteamId, live: bool, latest: Option<&CloudReport>) -> bool {
        if action == ConflictAction::Cancel { return true }
        if !live || owner == 0 || owner != self.owner || !self.can_apply(action) { return false }
        // A failed request may have no usable comparison left: preserve its
        // existing scoped recovery. A fresh read button, however, belongs to
        // the exact displayed review and capacity, not a replacement copy.
        if action == ConflictAction::CheckAgain
            && (self.resolving.is_some() || self.watch.is_some() || self.manual_retry_unsent) {
            return true;
        }
        latest.is_some_and(|r| {
            self.same_receipt(owner, self.app_id, r)
                && (!(is_source(action) || action == ConflictAction::CheckAgain)
                    || !restore_space_changed(self.report.restore_space(), r.restore_space()))
                && action_allowed(action, r, self.held_launch.is_some())
        })
    }

    fn selected_source(&self) -> Option<ConflictAction> {
        self.pending_source.filter(|action| is_source(*action) && self.can_apply(*action))
    }

    fn focused_control(&self) -> ReviewControl {
        if self.continue_focused {
            ReviewControl::Continue
        } else {
            ReviewControl::Action(self.focused)
        }
    }

    fn set_focus(&mut self, target: ReviewControl) {
        if self.focused_control() != target {
            self.confirm_latched = false;
        }
        self.continue_focused = target == ReviewControl::Continue;
        if let ReviewControl::Action(action) = target {
            self.focused = action;
        }
    }

    fn reset_focus(&mut self) {
        self.set_focus(ReviewControl::Action(ConflictAction::Cancel));
        self.confirm_latched = false;
    }

    fn cancel_presented_choice(&mut self) -> Option<ConflictAction> {
        // Cancel also owns the staged UI choice. If sending a held-launch
        // cancellation fails and this review remains visible, Continue must
        // not retain an affirmative selection the user just abandoned.
        self.pending_source = None;
        // A Cancel veto also retires a down contact on the old source, even
        // when no choice was staged yet and a held-cancel send fails.
        self.source_revision = self.source_revision.wrapping_add(1);
        // set_focus preserves the existing one-shot latch if A already
        // owned Cancel; repeated A isn't a new cancellation request.
        self.set_focus(ReviewControl::Action(ConflictAction::Cancel));
        Some(ConflictAction::Cancel)
    }

    /// A covering blocker may omit this renderer entirely. Do not carry a
    /// staged overwrite or focus into a resumed presentation after that gap.
    fn observe_presentation(&mut self, frame: u64, visible: bool) -> bool {
        let interrupted = !visible || match self.last_presented_frame {
            Some(previous) => frame < previous || frame > previous.saturating_add(1),
            None => frame != self.opened_frame,
        };
        self.last_presented_frame = visible.then_some(frame);
        if interrupted { self.reset_controls(frame); }
        interrupted
    }

    /// A contiguous render is not proof of the same input visit. The root
    /// page can change without skipping this modal, for example during a
    /// focus re-entry. Never carry the previous visit's staged source.
    fn observe_input_scope(&mut self, frame: u64, page_visit: u64, owner: SteamId, epoch: u64) -> bool {
        let scope = (page_visit, owner, epoch);
        let changed = self.last_input_scope.replace(scope).is_some_and(|old| old != scope);
        if changed {
            self.reset_controls(frame);
        }
        changed
    }

    fn reset_controls(&mut self, frame: u64) {
        self.pending_source = None;
        self.opened_frame = frame;
        self.reset_focus();
    }

    fn footer_controls(&self) -> Vec<ReviewControl> {
        use ConflictAction::*;
        use ReviewControl::*;
        // Preserve existing read-only retry / guarded offline launch as separate
        // actions. They are not alternate ways to consume a source choice.
        let available = self.actions();
        let mut controls = Vec::with_capacity(3);
        if self.resolving.is_none() && self.watch.is_none() && self.hold_cancel.is_none()
            && !self.manual_retry_unsent {
            controls.push(Continue);
        }
        controls.push(Action(Cancel));
        for action in [PlayWithoutSyncing, CheckAgain] {
            if available.contains(&action) || (action == PlayWithoutSyncing && self.family_block.is_some()
                && self.held_launch.is_some() && self.watch.is_none() && self.resolving.is_none()
                && self.hold_cancel.is_none() && !self.active_held_retry().is_some_and(HeldRefresh::clean)) {
                // Preserve the original affirmative shape but register no
                // focus/hit or dispatch while family availability denies it.
                controls.push(Action(action));
            }
        }
        controls
    }

    fn control_enabled(&self, control: ReviewControl) -> bool {
        match control {
            ReviewControl::Action(ConflictAction::Cancel) if self.hold_cancel.is_some() =>
                self.held_cancel_background_ready(),
            ReviewControl::Action(ConflictAction::Cancel) if self.active_held_retry().is_some_and(HeldRefresh::clean) => true,
            ReviewControl::Action(ConflictAction::Cancel) if self.watch.is_some() =>
                self.watch.as_ref().is_some_and(|w| w.close_only() || w.can_cancel()),
            ReviewControl::Action(action) => self.can_apply(action),
            ReviewControl::Continue => self.selected_source().is_some(),
        }
    }

    fn focus_control_pointer(&mut self, control: ReviewControl, armed: bool) {
        if armed && self.control_enabled(control) {
            self.set_focus(control);
        }
    }

    pub(crate) fn move_focus(&mut self, dir: Dir) {
        use ConflictAction::*;
        use ReviewControl::*;
        let current = self.focused_control();
        if !self.control_enabled(current) {
            self.reset_focus();
            return;
        }
        let target = match (current, dir) {
            // Card order is cloud (left), then local (right).
            (Action(UseCloudWithBackup), Dir::Right) => Some(Action(KeepLocalUpload)),
            (Action(KeepLocalUpload), Dir::Left) => Some(Action(UseCloudWithBackup)),
            (Action(action), Dir::Down) if is_source(action) => Some(if self.selected_source().is_some() {
                Continue
            } else {
                Action(Cancel)
            }),
            (Action(action), _) if is_source(action) => None,
            (_, Dir::Up) => self.selected_source()
                .or_else(|| [UseCloudWithBackup, KeepLocalUpload].into_iter().find(|action| self.can_apply(*action)))
                .map(Action),
            (_, Dir::Left | Dir::Right) => {
                let footer: Vec<_> = self.footer_controls().into_iter()
                    .filter(|control| self.control_enabled(*control)).collect();
                footer.iter().position(|control| *control == current).and_then(|index| {
                    let next = if matches!(dir, Dir::Left) { index.checked_sub(1) } else { index.checked_add(1) };
                    next.and_then(|next| footer.get(next).copied())
                })
            }
            (_, Dir::Down) => None,
        };
        if let Some(target) = target.filter(|target| self.control_enabled(*target)) {
            self.set_focus(target);
        }
    }

    // Layout can hide a still-logically-enabled control without delivering a
    // navigation press. Do not let it retain focus and silently reappear armed.
    fn reconcile_painted_focus(&mut self, targets: &[ReviewTarget]) -> bool {
        let current = self.focused_control();
        if current == ReviewControl::Action(ConflictAction::Cancel)
            || targets.iter().any(|&(control, _)| control == current) {
            return false;
        }
        self.reset_focus();
        // An in-flight pointer contact must not recover its old identity
        // when the previous arrangement comes back.
        self.source_revision = self.source_revision.wrapping_add(1);
        true
    }

    fn move_painted_focus(&mut self, dir: Dir, targets: &[ReviewTarget]) {
        use ConflictAction::*;
        use ReviewControl::*;

        let enabled = |target| self.control_enabled(target);
        let current = self.focused_control();
        let Some(&(_, rect)) = targets.iter().find(|&&(target, _)| target == current) else {
            if current != Action(Cancel) {
                self.reset_focus();
            }
            return;
        };
        let source = |control| matches!(control, Action(action) if is_source(action));
        let shown = |control| enabled(control) && targets.iter().any(|&(target, _)| target == control);
        let target = if source(current) && matches!(dir, Dir::Down) {
            // Preserve the deliberate source-to-Continue step (or safe Cancel
            // when not staged), even if that button wraps to a separate row.
            Some(if self.selected_source().is_some() { Continue } else { Action(Cancel) })
        } else {
            // Navigate only targets painted and enabled in this pass. A
            // wrapped footer is not a single horizontal sequence: take the
            // nearest physical row first, then align with the current column.
            let center = rect.center();
            targets.iter()
                .filter(|&&(candidate, _)| candidate != current && enabled(candidate))
                .filter_map(|&(candidate, bounds)| {
                    let delta = bounds.center() - center;
                    let same_row = bounds.top() == rect.top();
                    let score = match dir {
                        Dir::Left if same_row && delta.x < 0.0 => (-delta.x, 0.0),
                        Dir::Right if same_row && delta.x > 0.0 => (delta.x, 0.0),
                        Dir::Up if !same_row && delta.y < 0.0 => (-delta.y, delta.x.abs()),
                        Dir::Down if !same_row && delta.y > 0.0 => (delta.y, delta.x.abs()),
                        _ => return None,
                    };
                    Some((candidate, score))
                })
                .min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
                .map(|(candidate, _)| candidate)
        };
        if let Some(target) = target.filter(|&target| shown(target)) {
            self.set_focus(target);
        }
    }

    /// Report invalidation must retire a staged source even while confirm is
    /// latched. Otherwise a stale choice can survive repeated A, pointer
    /// activation or navigation and become armed again without a new review.
    fn retire_stale_source(&mut self, frame: u64) -> bool {
        if self.pending_source.is_some() && self.selected_source().is_none() {
            self.reset_controls(frame);
            return true;
        }
        false
    }

    fn activate_control(&mut self, control: ReviewControl, frame: u64) -> Option<ConflictAction> {
        if self.retire_stale_source(frame)
            || !self.armed(frame) || self.confirm_latched || self.last_confirm_frame == Some(frame) {
            return None;
        }
        if !self.control_enabled(control) {
            self.reset_controls(frame);
            return None;
        }
        self.confirm_latched = true;
        self.last_confirm_frame = Some(frame);
        match control {
            ReviewControl::Action(action) if is_source(action) => {
                self.source_revision = self.source_revision.wrapping_add(1);
                self.pending_source = Some(action);
                None
            }
            ReviewControl::Continue => self.pending_source.take(),
            ReviewControl::Action(ConflictAction::Cancel) => self.cancel_presented_choice(),
            ReviewControl::Action(action) => Some(action),
        }
    }

    fn click_control(&mut self, control: ReviewControl, frame: u64) -> Option<ConflictAction> {
        if self.retire_stale_source(frame) || !self.armed(frame) || !self.control_enabled(control) {
            return None;
        }
        self.set_focus(control);
        self.activate_control(control, frame)
    }

    #[cfg(test)]
    fn choose_presented_frame_press(
        &mut self, presses: &[(Press, bool)], frame: u64,
        ready: bool, visible: Option<&[ReviewControl]>, focus_moved: impl FnMut(),
    ) -> Option<ConflictAction> {
        self.route_review_press(presses, frame, ready, ReviewPresentation::Logical(visible), focus_moved)
    }

    #[cfg(test)]
    fn route_review_press(
        &mut self, presses: &[(Press, bool)], frame: u64, ready: bool,
        presentation: ReviewPresentation<'_>, focus_moved: impl FnMut(),
    ) -> Option<ConflictAction> {
        self.route_review_press_in_presentation(presses, frame, self.armed(frame), ready,
            presentation, focus_moved)
    }

    fn route_review_press_in_presentation(
        &mut self, presses: &[(Press, bool)], frame: u64,
        owned_back: bool, ready: bool, presentation: ReviewPresentation<'_>,
        mut focus_moved: impl FnMut(),
    ) -> Option<ConflictAction> {
        // Back vetoes A even when it is an inherited/repeated event. Only a
        // fresh Back on an already-owned review may cancel; an animation on
        // that review need not finish first.
        if presses.iter().any(|&(press, _)| press == Press::B) {
            return if presses.iter().any(|&(press, repeated)| press == Press::B && !repeated) {
                self.handle_back(owned_back)
            } else { None };
        }
        if !ready { return None; } // consume, do not queue opener/held presses
        let moved = presses.iter().any(|(press, _)| matches!(press, Press::Move(_)));
        let scrolled = presses.iter().any(|&(press, _)| matches!(press, Press::Scroll(n) if n != 0));
        for &(press, repeated) in presses {
            // A and direction can enter one batch in either order. Route the
            // direction first by dropping every A in that batch; never confirm
            // the old or the not-yet-presented focus (including offline Play).
            if press == Press::A && (repeated || scrolled || moved
                || !presentation.contains(self.focused_control())) {
                continue;
            }
            let before = self.focused_control();
            if let (Press::Move(dir), ReviewPresentation::Painted(targets)) = (press, &presentation) {
                if !self.retire_stale_source(frame) && self.armed(frame) {
                    self.move_painted_focus(dir, targets);
                }
            } else if let Some(action) = self.handle_press(press, frame) {
                return Some(action);
            }
            if matches!(press, Press::Move(_)) && before != self.focused_control() { focus_moved(); }
        }
        None
    }

    fn handle_back(&mut self, owned: bool) -> Option<ConflictAction> {
        if !owned || !self.control_enabled(ReviewControl::Action(ConflictAction::Cancel)) {
            return None;
        }
        self.confirm_latched = false;
        self.cancel_presented_choice()
    }

    pub(crate) fn handle_press(&mut self, press: Press, frame: u64) -> Option<ConflictAction> {
        match press {
            // The opening/replacement frame may still contain the previous
            // card's Back. The input batch is consumed, not reinterpreted.
            Press::B => self.handle_back(self.armed(frame)),
            Press::Move(dir) => {
                if !self.retire_stale_source(frame) && self.armed(frame) { self.move_focus(dir); }
                None
            }
            Press::A => self.activate_control(self.focused_control(), frame),
            _ => None,
        }
    }

}

// A dismissal is a weak presentation tombstone for exactly one held
// review. It grants no authority over the independently pending actor.
#[derive(Clone)]
struct BackgroundHeldCancel {
    scope: client::LaunchScope,
    review: std::sync::Weak<()>,
}

impl BackgroundHeldCancel {
    fn matches(&self, scope: client::LaunchScope, report: &CloudReport) -> bool {
        self.scope == scope && report.app_id == scope.app_id
            && report.review.as_ref().is_some_and(|review|
                self.review.ptr_eq(&Arc::downgrade(review)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackgroundHeldReceipt {
    Waiting,
    Terminal,
    Rejected,
}

/// Controller for Big Picture's Cloud Save Conflict Review modal.
#[derive(Default)]
pub(crate) struct ReviewModal {
    session: Option<ReviewSession>,
    // Mark the exact conflict actually painted on the current foreground
    // pass, not a merely open modal or a previous AppID.
    initial_conflict_paint: Option<(u64, u64, crate::builtin::library::InitialCloudConflictKey)>,
    unavailable_hold: Option<client::LaunchScope>,
    background_held_cancel: Option<BackgroundHeldCancel>,
    // Retiring a view does not consume its Library ticket. Remember stale
    // receipt identities weakly so that ticket cannot reopen on a new copy.
    retired_hold_copies: Vec<std::sync::Weak<()>>,
    // One input pass with no rendered card: drain the old owner's queued
    // input instead of delivering it to the page or a replacement modal.
    retiring_frame: Option<u64>,
}

impl ReviewModal {
    pub(crate) fn is_open(&self) -> bool {
        self.session.is_some() || self.retiring_frame.is_some()
    }

    pub(crate) fn painted_initial_conflict(&self, ctx: &egui::Context)
        -> Option<&crate::builtin::library::InitialCloudConflictKey>
    {
        let (frame, pass, key) = self.initial_conflict_paint.as_ref()?;
        (*frame == ctx.cumulative_frame_nr() && *pass == ctx.current_pass_index() as u64
            && !ctx.will_discard()).then_some(key)
    }

    fn begin_sync(&mut self, frame: u64) -> bool {
        if self.retiring_frame != Some(frame) {
            self.retiring_frame = None;
        }
        self.session.is_some()
    }

    fn finish_sync(&mut self, had_review: bool, frame: u64) {
        if had_review && self.session.is_none() {
            self.retiring_frame = Some(frame);
        }
    }

    pub(crate) fn close(&mut self) {
        self.session = None;
    }

    fn background_timed_out_cancel(&mut self, state: &client::State,
        now: std::time::Instant, frame: u64) -> Option<ReviewSession> {
        let session = self.session.as_ref()?;
        if !session.held_cancel_background_ready() || !session.held_cancel_is_late(now) {
            return None;
        }
        // Revalidate the still-owned review at dispatch. A timeout does not
        // broaden the old token to a different receipt, login or turn.
        let scope = session.held_cancel_scope(state)?;
        if state.cloud_hold_cancel_rejected == Some(scope) { return None; }
        let key = BackgroundHeldCancel { scope, review: Arc::downgrade(session.report.review.as_ref()?) };
        self.background_held_cancel = Some(key);
        let dismissed = self.take();
        self.finish_sync(dismissed.is_some(), frame);
        dismissed
    }

    fn prune_background_held_cancel(&mut self, state: &client::State) {
        if self.background_held_cancel.as_ref().is_some_and(|key|
            key.scope.owner != state.steam_id || key.scope.login_epoch != state.launch_epoch
                || key.review.strong_count() == 0)
        {
            self.background_held_cancel = None;
        }
    }

    fn hides_background_held_cancel(&self, scope: client::LaunchScope, report: &CloudReport) -> bool {
        self.background_held_cancel.as_ref().is_some_and(|key| key.matches(scope, report))
    }

    fn background_held_receipt(&self, state: &client::State, scope: client::LaunchScope,
        report: &CloudReport) -> Option<BackgroundHeldReceipt> {
        if !self.hides_background_held_cancel(scope, report)
            || state.steam_id != scope.owner || state.launch_epoch != scope.login_epoch
            || !crate::offline_ui::cloud_live(state)
        {
            return None;
        }
        if state.matches_applied_launch_outcome(&scope, &client::LaunchOutcome::Cancelled)
            || state.matches_applied_launch_outcome(&scope, &client::LaunchOutcome::Started)
        {
            // Even after a real terminal, keep the weak presentation fence
            // against stale Library snapshots until the token dies.
            Some(BackgroundHeldReceipt::Terminal)
        } else if state.cloud_hold_cancel_rejected == Some(scope)
            && current_held_review(state, scope).is_some_and(|current| same_live_report(current, report))
        {
            Some(BackgroundHeldReceipt::Rejected)
        } else {
            Some(BackgroundHeldReceipt::Waiting)
        }
    }

    fn accept_background_held_rejection(&mut self, state: &client::State, scope: client::LaunchScope,
        report: &CloudReport) -> bool {
        if self.background_held_receipt(state, scope, report) != Some(BackgroundHeldReceipt::Rejected) {
            return false;
        }
        self.background_held_cancel = None;
        true
    }

    fn forget_held_copy(&mut self, report: &CloudReport) {
        self.retired_hold_copies.retain(|r| r.strong_count() != 0);
        if let Some(token) = &report.review {
            let key = Arc::downgrade(token);
            if !self.retired_hold_copies.iter().any(|r| r.ptr_eq(&key)) {
                self.retired_hold_copies.push(key);
            }
        }
    }

    fn retire_changed_copy(&mut self, frame: u64) {
        if let Some(s) = self.take() {
            if s.held_launch.is_some() { self.forget_held_copy(&s.report); }
            self.finish_sync(true, frame);
        }
    }

    fn bind_held_copy(&mut self, state: &client::State, scope: client::LaunchScope,
        dir: &std::path::Path, report: &CloudReport) -> Option<client::CloudReportSource> {
        let token = Arc::downgrade(report.review.as_ref()?);
        self.retired_hold_copies.retain(|r| r.strong_count() != 0);
        if self.retired_hold_copies.iter().any(|r| r.ptr_eq(&token)) { return None; }
        let source = self.session.as_ref().filter(|s| s.origin == Some(scope) && same_live_report(&s.report, report))
            .and_then(|s| s.held_copy.clone())
            .or_else(|| state.cloud_source_for_manual_review(scope.app_id, dir, report).map(|(source, _)| source))
            .or_else(|| client::CloudReportSource::capture(scope.owner, scope.login_epoch, scope.app_id, dir));
        let source = source.filter(|source| source.install_dir() == dir && source.still_current());
        if source.is_none() { self.forget_held_copy(report); }
        source
    }

    /// Same visibility/owner proof at synchronization and at the actual
    /// renderer. This does not cancel/continue any launch or erase receipts.
    fn retire_invalid_session(&mut self, state: &client::State, live: bool) {
        if self.session.as_ref().is_some_and(|s| !live || state.steam_id == 0
            || s.owner != state.steam_id
            || (s.login_epoch != 0 && s.login_epoch != state.launch_epoch)
            || s.displaced_by_held_review(state))
        { self.close(); }
    }

    pub(crate) fn take(&mut self) -> Option<ReviewSession> {
        self.session.take()
    }

    #[cfg(test)]
    pub(crate) fn focused(&self) -> Option<ConflictAction> {
        self.session.as_ref().map(|s| s.focused)
    }

    /// Open a manual conflict review from Big Picture's Manage page.
    pub(crate) fn open_manual(
        &mut self,
        owner: SteamId,
        app_id: AppId,
        install_dir: PathBuf,
        report: CloudReport,
        drive: DriveLocation,
        frame: u64,
    ) {
        if owner == 0 || app_id == 0 || report.app_id != app_id || install_dir.as_os_str().is_empty() || !report_ready(&report) {
            // Selecting an unavailable target is not permission to keep the old
            // manual dialog (including its armed overwrite) behind the new one.
            if self.session.as_ref().is_some_and(|s| s.held_launch.is_none() || s.owner != owner) {
                self.close();
            }
            return;
        }
        if let Some(session) = self.session.as_mut().filter(|s| {
            s.held_launch.is_none() && s.install_dir == install_dir && s.drive == drive && s.same_receipt(owner, app_id, &report)
        }) {
            session.refresh_presented_capacity(&report, frame);
            return;
        }
        self.session = Some(ReviewSession::open(
            owner,
            app_id,
            install_dir,
            report,
            None,
            drive,
            frame,
        ));
    }

    /// A Properties view may open only its own still-current, signed receipt.
    pub(crate) fn open_manual_scoped(
        &mut self, state: &client::State, source: client::CloudReportSource, read: u64,
        report: &CloudReport, drive: DriveLocation, visit: u64, frame: u64,
    ) {
        let live_report = (source.still_current() && verified_origin(state, report) == Some(None))
            .then(|| state.cloud_report_for(&source, read).filter(|r| same_live_report(report, r)).cloned())
            .flatten();
        let Some(live_report) = live_report else {
            // An expired opener from another copy/visit must not dismiss the
            // newer open review. The normal live sync validates that review.
            if self.session.as_ref().is_some_and(|s| s.manual_copy.as_ref()
                .is_some_and(|(old, old_read, old_visit)|
                    old == &source && *old_read == read && *old_visit == Some(visit)))
            { self.close(); }
            return;
        };
        self.open_manual(state.steam_id, source.app_id(), source.install_dir().to_owned(), live_report, drive, frame);
        if let Some(s) = self.session.as_mut().filter(|s| s.held_launch.is_none()) {
            let copy = Some((source, read, Some(visit)));
            if s.manual_copy != copy {
                s.manual_copy = copy;
                s.manual_retry = None;
                s.manual_retry_unsent = false;
                // A scoped retry replaces only the read generation in-place.
                // A fresh manual opener gets no previous visit's view state.
                s.reading = ReviewReading::default();
                s.presentation_visit = REVIEW_VISITS.fetch_add(1, Ordering::Relaxed);
                s.reset_controls(frame);
            }
            s.login_epoch = state.launch_epoch;
        }
    }

    /// Synchronize with a launch-held conflict from `Library::cloud_hold`.
    pub(crate) fn sync_launch_hold(
        &mut self,
        owner: SteamId,
        hold: Option<(AppId, PathBuf, CloudReport, client::LaunchArgs, DriveLocation)>,
        frame: u64,
    ) {
        match hold {
            Some((app_id, install_dir, report, args, drive)) => {
                if owner == 0 || app_id == 0 || report.app_id != app_id || install_dir.as_os_str().is_empty() || !report_ready(&report) {
                    if self.session.as_ref().is_some_and(|s| s.held_launch.is_some()) {
                        self.session = None;
                    }
                    return;
                }
                let same = self.session.as_ref().is_some_and(|s| {
                    s.held_launch.is_some()
                        && s.install_dir == install_dir
                        && s.drive == drive
                        && s.same_receipt(owner, app_id, &report)
                });
                if !same {
                    self.session = Some(ReviewSession::open(
                        owner,
                        app_id,
                        install_dir,
                        report,
                        Some(args),
                        drive,
                        frame,
                    ));
                } else if let Some(session) = self.session.as_mut() {
                    session.refresh_presented_capacity(&report, frame);
                }
            }
            None => {
                if self.session.as_ref().is_some_and(|s| s.held_launch.is_some()) {
                    self.session = None;
                }
            }
        }
    }

    /// Retire any open conflict review that is no longer valid (offline, account
    /// switched, sync started, game launched, or underlying receipt changed).
    /// While `session.resolving` is active, keeps the modal open with progress,
    /// inline retry on error, or automatic refresh on `review_changed`.
    pub(crate) fn revalidate<'a>(
        &mut self,
        frame: u64,
        owner: SteamId,
        live: bool,
        syncing: impl Fn(AppId) -> bool,
        playing: Option<AppId>,
        launching: Option<AppId>,
        latest_report: impl Fn(AppId) -> Option<&'a CloudReport>,
    ) {
        let Some(session) = self.session.as_mut() else { return };
        if owner == 0
            || !live
            || session.owner != owner
            || playing == Some(session.app_id)
            || launching == Some(session.app_id)
        {
            self.session = None;
            return;
        }
        if session.watch.is_some() || session.hold_cancel.is_some() { return; }
        if session.resolving.is_some() {
            if syncing(session.app_id) {
                return;
            }
            if let Some(rep) = latest_report(session.app_id) {
                if rep.app_id != session.app_id {
                    self.session = None;
                    return;
                }
                if report_ready(rep) && session.same_receipt(owner, session.app_id, rep) {
                    if restore_space_changed(session.report.restore_space(), rep.restore_space()) {
                        if session.resolving.as_ref().is_some_and(|res| {
                            res.action == ConflictAction::CheckAgain && res.error.is_none()
                        }) {
                            session.resolving = None;
                            session.manual_retry_unsent = false;
                        }
                        session.refresh_presented_capacity(rep, frame);
                    }
                    return;
                }
                if !rep.errors.is_empty() {
                    // The backend detail can include local paths. This screen
                    // offers a read-only recheck, never replaying the choice.
                    let msg = client::cloud::CloudIssue::from_report(rep).map(issue_reason)
                        .unwrap_or(t!("Check the connection, then recheck both saves or cancel. Rechecking does not overwrite either copy."))
                        .to_owned();
                    if let Some(res) = session.resolving.as_mut()
                        && res.error.as_deref() != Some(msg.as_str()) {
                        res.error = Some(msg);
                        session.reset_controls(frame);
                    }
                    return;
                }
                if report_ready(rep) {
                    // Concurrent external mutation (`review_changed`): refresh diff with Cancel focused.
                    session.resolving = None;
                    session.manual_retry_unsent = false;
                    session.replace_presented_report(rep.clone(), frame);
                    return;
                }
            }
            // No sync and no current report means there is no receipt to wait
            // on. Retire it just as we do after a clean zero-conflict result.
            self.session = None;
            return;
        }
        if syncing(session.app_id) || !report_ready(&session.report) {
            self.session = None;
            return;
        }
        // The library's held launch and the currently authenticated report must
        // agree, just like a manual review. Neither one grants consent alone.
        if let Some(rep) = latest_report(session.app_id)
            .filter(|rep| session.same_receipt(owner, session.app_id, rep))
        {
            session.refresh_presented_capacity(rep, frame);
        } else {
            self.session = None;
        }
    }

    pub(crate) fn handle_press(&mut self, press: Press, frame: u64) -> Option<ConflictAction> {
        self.session.as_mut()?.handle_press(press, frame)
    }


    #[cfg(test)]
    fn choose_frame_press(
        &mut self,
        presses: &[(Press, bool)],
        frame: u64,
        focus_moved: impl FnMut(),
    ) -> Option<ConflictAction> {
        self.session.as_mut()?.choose_presented_frame_press(presses, frame, true, None, focus_moved)
    }
}

/// The visible selection and the installed copy must remain the same.
fn manual_copy_current(bp: &BigPicture, app: &SteamApp, s: &ReviewSession) -> bool {
    if let Some(args) = &s.held_launch {
        return app.demo || s.held_copy_current(resolve_hold_install_dir(app, s.app_id, args).ok().flatten().as_deref(),
            DriveLocation::for_install(app, &s.install_dir));
    }
    let Some((source, _, visit)) = s.manual_copy.as_ref() else {
        return !client::STANDALONE_ARM || app.demo;
    };
    let dir = if let Some(visit) = visit {
        if *visit != bp.page_since.to_bits() { return false; }
        let Some(g) = bp.installation(app, s.app_id) else { return false; };
        &g.install_dir
    } else {
        &s.install_dir
    };
    s.install_dir == *dir && source.install_dir() == dir.as_path()
        && source.app_id() == s.app_id && source.still_current()
        && DriveLocation::for_install(app, dir) == s.drive
}

/// Match the exact manual read, not an AppID-only or an older completion.
fn current_manual_retry_report<'a>(
    state: &'a client::State, source: &client::CloudReportSource, request: u64,
) -> Option<(u64, &'a CloudReport)> {
    let read = state.cloud_read_for_request(source, request)?;
    let report = state.cloud_report_for(source, read)?;
    source.still_current().then_some((read, report))
}

/// Resolve the install directory for a launch-held conflict while preserving
/// ARM64 multi-copy / SD-card selection semantics.
fn resolve_hold_install_dir(
    app: &SteamApp,
    app_id: AppId,
    args: &client::LaunchArgs,
) -> Result<Option<PathBuf>, String> {
    let default_dir = app
        .local
        .games
        .iter()
        .find(|g| g.app_id == app_id)
        .map(|g| g.install_dir.clone());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        match args.selected_install_dir(app_id, &app.local.installations) {
            Ok(Some(selected)) => Ok(Some(selected)),
            Ok(None) => Ok(default_dir),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = args;
        Ok(default_dir)
    }
}

/// Sync Big Picture's conflict modal state with `Library::cloud_hold` and `State`.
pub(crate) fn sync_state(
    bp: &mut BigPicture,
    app: &mut SteamApp,
    actions: &mut Vec<extensions::Action>,
    frame: u64,
) {
    let had_review = bp.cloud_conflict.begin_sync(frame);
    let owner = app.state.steam_id;
    let epoch = app.state.launch_epoch;
    let live = (!app.demo || crate::demo::mock_cloud_active()) && crate::offline_ui::cloud_live(&app.state);
    if !live {
        bp.cloud_conflict.unavailable_hold = None;
    }
    bp.cloud_conflict.retire_invalid_session(&app.state, live);
    bp.cloud_conflict.prune_background_held_cancel(&app.state);

    // Other existing manual entry points (e.g. Settings) must prove the
    // same worker copy before they can display or act on a generic report.
    if !app.demo && let Some(session) = bp.cloud_conflict.session.as_mut().filter(|s|
        s.held_launch.is_none() && s.manual_copy.is_none() && s.legacy_manual_check.is_none()
            && !s.resolving.as_ref().is_some_and(|r| r.action == ConflictAction::CheckAgain))
    {
        session.manual_copy = app.state.cloud_source_for_manual_review(session.app_id, &session.install_dir, &session.report)
            .map(|(source, read)| (source, read, None));
    }
    if bp.cloud_conflict.session.as_ref().is_some_and(|s| !manual_copy_current(bp, app, s)) {
        bp.cloud_conflict.retire_changed_copy(frame);
    }

    let shared = if live {
        screens::with_library(app, actions, |lib, ctx| lib.pending_scoped_cloud_hold(ctx.state)).flatten()
    } else { None };
    if let Some((scope, report, _, shared_watch, shared_cancel, rejected)) = shared.as_ref() {
        if live {
            match bp.cloud_conflict.background_held_receipt(&app.state, *scope, report) {
                Some(BackgroundHeldReceipt::Terminal) => {
                    screens::with_library(app, actions, |lib, ctx|
                        lib.clear_scoped_cloud_hold_after_receipt(ctx.state, *scope, report));
                }
                Some(BackgroundHeldReceipt::Rejected) => {
                    // The exact actor refusal settles only this cancel wait.
                    // Make that definitive rejection observable through the
                    // normal review, never manufacture a Cancelled outcome.
                    if screens::with_library(app, actions, |lib, _|
                        lib.remember_scoped_cloud_work(*scope, report, None, None, true)).is_some()
                    {
                        bp.cloud_conflict.accept_background_held_rejection(&app.state, *scope, report);
                    }
                }
                _ => {}
            }
        }
        if let Some(session) = bp.cloud_conflict.session.as_mut().filter(|session|
            session.origin == Some(*scope) && same_live_report(&session.report, report))
        {
            // The same token may have been submitted/cancelled in desktop mode.
            let mut control_changed = false;
            if let Some(watch) = shared_watch {
                if let Some(local) = session.watch.as_mut() {
                    control_changed |= local.sync_cancel_from(watch);
                } else {
                    session.watch = Some(watch.clone());
                    control_changed = true;
                }
            }
            if session.hold_cancel.is_none() && shared_cancel.is_some() {
                session.hold_cancel = *shared_cancel;
                control_changed = true;
            }
            if *rejected && !session.hold_cancel_rejected {
                session.hold_cancel_rejected = true;
                control_changed = true;
            }
            if control_changed { session.reset_controls(frame); }
        }
    }
    let mut retire = None;
    let mut finished = false;
    let mut renewed_held = false;
    if let Some(session) = bp.cloud_conflict.session.as_mut() {
        if session.login_epoch == 0 { session.login_epoch = epoch; }
        // A receipt can turn Back from cancel to close (or expose retry).
        // Do not deliver a gesture queued for the former set of controls.
        if let Some(watch) = session.watch.as_mut() {
            let before = (watch.cancel_label(), watch.can_cancel(), watch.failed());
            watch.observe(&app.state);
            let terminal = watch.held_retry.as_mut().is_some_and(|retry| retry.observe_outcome(&app.state, &session.report));
            if terminal || before != (watch.cancel_label(), watch.can_cancel(), watch.failed()) {
                session.reset_controls(frame);
            }
        }
        if session.held_retry.as_mut().is_some_and(|retry| retry.observe_outcome(&app.state, &session.report)) {
            if session.held_retry.as_ref().is_some_and(HeldRefresh::failed)
                && let Some(res) = session.resolving.as_mut() {
                res.error = Some(recheck_unconfirmed_note().into());
            }
            session.reset_controls(frame);
        }
        if session.hold_cancel.is_some() {
            finished=session.origin.is_some_and(|scope|app.state.matches_applied_launch_outcome(&scope,&client::LaunchOutcome::Cancelled));
            if !finished&&session.origin.is_some_and(|scope|app.state.cloud_hold_cancel_rejected==Some(scope)){
                session.hold_cancel=None;session.hold_cancel_rejected=true;session.reset_controls(frame);
            }
            if finished{retire=session.origin.map(|scope|(scope,session.report.clone()));}
            if session.origin.is_some_and(|scope|app.state.launch_scope.is_some_and(|current|!scope.same_turn(&current))){finished=true;}
        } else if let Some(watch) = session.watch.as_mut() {
            let replacement=replacement_for_choice(&app.state,&session.report,session.origin,watch).and_then(|(origin, report)| {
                if let Some((source, _, _)) = &session.manual_copy {
                    let (issued, read) = app.state.cloud_source_for_manual_review(session.app_id, &session.install_dir, report)?;
                    (issued == *source).then(|| (origin, report.clone(), Some(read)))
                } else {
                    Some((origin, report.clone(), None))
                }
            });
            // A late terminal for an old turn must not prevent a verified new
            // holder from becoming visible; never clear that newer holder.
            let superseded=watch.terminal()&&session.origin.is_some_and(|old|
                app.state.launch_scope.is_some_and(|current|!old.same_turn(&current)
                    &&app.state.matches_applied_launch_outcome(&current,&client::LaunchOutcome::HeldCloudReview)));
            finished=replacement.is_none()&&(!watch.current(&app.state)||watch.finished()||watch.bypass_admitted()||superseded);
            if finished&&watch.current(&app.state){
                retire=session.origin.filter(|scope|watch.admitted_for(*scope,&session.report))
                    .map(|scope|(scope,session.report.clone()));
            }
            if let Some((origin, report, read)) = replacement {
                if let (Some(read), Some((_, current, _))) = (read, session.manual_copy.as_mut()) {
                    *current = read;
                    session.manual_retry_unsent = false;
                }
                // Existing copy and drive were exact-checked above; only
                // the actor-approved turn/report changes, not the install.
                session.replace_choice_report(origin, report, frame);
                renewed_held = origin.is_some();
            }
        }
    }
    if finished {
        bp.cloud_conflict.close();
        if let Some((scope, report)) = retire {
            screens::with_library(app, actions, |lib, ctx|
                lib.clear_scoped_cloud_hold_after_receipt(ctx.state, scope, &report));
        }
    }
    // Mode switches must not create a second submission from the same held
    // review. The Library retains the same exact pending ticket for desktop.
    if bp.cloud_conflict.session.is_none() && live {
        let pending = screens::with_library(app, actions, |lib, ctx| lib.pending_scoped_cloud_hold(ctx.state)).flatten();
        let active_hold = app.state.launch_scope.filter(|scope| current_held_review(&app.state, *scope).is_some());
        // An old library presentation is not authority to re-open over a new
        // held turn. Active same-turn choice/cancel receipts remain separate.
        let pending = pending.filter(|(scope, report, _, watch, cancel_wait, _)| {
            if bp.cloud_conflict.hides_background_held_cancel(*scope, report) {
                return false;
            }
            // Library may retain an actual older outstanding ticket; that
            // is not permission to re-open it over an unrelated CloudFailed
            // card. The independent receipt remains in Library/State.
            if held_review_displaced_by_failure(&app.state, *scope, report, watch.as_ref()) {
                return false;
            }
            if watch.is_some() || cancel_wait.is_some() {
                active_hold.is_none_or(|current| scope.same_turn(&current)
                    || watch.as_ref().is_some_and(|watch|
                        watch.accepted_successor(&app.state, *scope, report) == Some(current)))
            } else {
                // A rejection alone can't resurrect a removed/replaced offer.
                current_held_review(&app.state, *scope).is_some_and(|current| same_live_report(report, current))
            }
        });
        if let Some((scope, report, args, mut watch, cancel_wait, cancel_rejected)) = pending {
            let mut show = true;
            if let Some(watch) = watch.as_mut() {
                watch.observe(&app.state);
                if watch.is_backgrounded() {
                    show = false;
                    if watch.finished() || watch.bypass_admitted() {
                        screens::with_library(app, actions, |lib, ctx|
                            lib.clear_scoped_cloud_hold_after_receipt(ctx.state, scope, &report));
                    }
                    // Library's scoped report consumer may publish a genuinely
                    // new review. A hidden ticket must not re-open its old one.
                }
            }
            if show && let Ok(Some(dir)) = resolve_hold_install_dir(app, scope.app_id, &args) {
                let drive = DriveLocation::for_install(app, &dir);
                let report = live_held_report(&app.state, scope, report);
                let source = if app.demo { None } else { bp.cloud_conflict.bind_held_copy(&app.state, scope, &dir, &report) };
                if app.demo || source.is_some() {
                    let mut session = ReviewSession::open(owner, scope.app_id, dir, report, Some(args), drive, frame);
                    session.held_copy = source;
                    session.login_epoch = epoch;
                    session.origin = Some(scope);
                    session.watch = watch;
                    session.hold_cancel = cancel_wait;
                    session.hold_cancel_rejected = cancel_rejected;
                    bp.cloud_conflict.session = Some(session);
                }
            }
        }
    }
    // An in-flight or failed ticket owns this presentation. AppID-only
    // CloudSyncing, CloudReport and launch events cannot finish it.
    let watching = bp.cloud_conflict.session.as_ref().is_some_and(|s| s.watch.is_some()
        || s.hold_cancel.is_some() || s.hold_cancel_rejected || s.resolving.as_ref().is_some_and(|r| r.action == ConflictAction::CheckAgain));
    if watching && live {
        let mut close_manual = false;
        if let Some(s) = bp.cloud_conflict.session.as_mut()
            && let (Some((source, read, _)), Some((request, began))) = (s.manual_copy.as_mut(), s.manual_retry)
        {
            if let Some((next, report)) = current_manual_retry_report(&app.state, source, request) {
                s.manual_retry = None;
                if report_ready(report) && verified_origin(&app.state, report) == Some(None) {
                    *read = next;
                    s.resolving = None;
                    s.replace_presented_report(report.clone(), frame);
                } else if report.errors.is_empty() && report.conflicts.is_empty() && !report.review_changed {
                    close_manual = true;
                } else {
                    let issue = client::cloud::CloudIssue::from_report(report).map(issue_reason)
                        .unwrap_or(t!("Check the connection, then recheck both saves or cancel. Rechecking does not overwrite either copy."));
                    if let Some(res) = s.resolving.as_mut() { res.error = Some(issue.into()); }
                    s.reset_controls(frame);
                }
            } else {
                let rejected = app.state.cloud_check_rejected(source, request);
                let expired = began.elapsed() >= std::time::Duration::from_secs(10)
                    && !app.state.cloud_syncing.contains(&s.app_id);
                if rejected || expired {
                    s.finish_manual_recheck_unconfirmed(frame, rejected);
                }
            }
        }
        // A held retry without a choice watch (e.g. the earlier choice was
        // never enqueued) still requires a fresh exact scoped read receipt.
        if let Some(session) = bp.cloud_conflict.session.as_mut().filter(|s| s.watch.is_none()) {
            if let Some(report) = session.held_retry.as_ref().and_then(|retry|
                retry.replacement(&app.state, &session.report, session.origin?)).cloned() {
                session.held_retry = None;
                session.resolving = None;
                session.manual_retry_unsent = false;
                session.replace_presented_report(report, frame);
            } else if session.finish_legacy_manual_check(&app.state, std::time::Instant::now(), frame) {
                close_manual = true;
            }
        }
        if close_manual { bp.cloud_conflict.close(); }
    }
    if !watching && live && !renewed_held {
        let hold = screens::with_library(app, actions, |lib, ctx| lib.scoped_cloud_hold_snapshot(ctx.state)).flatten();
        if let Some((scope, report, args)) = hold.filter(|(scope, report, _)|
            !bp.cloud_conflict.hides_background_held_cancel(*scope, report)) {
            let app_id = scope.app_id;
            if app.state.matches_applied_launch_outcome(&scope, &client::LaunchOutcome::HeldCloudReview)
                && verified_origin(&app.state, &report) == Some(Some(scope)) {
                match resolve_hold_install_dir(app, app_id, &args) {
                    Ok(Some(dir)) => {
                        let drive = DriveLocation::for_install(app, &dir);
                        if bp.cloud_conflict.session.as_ref().is_some_and(|s| s.origin != Some(scope)) {
                            bp.cloud_conflict.close();
                        }
                        let report = live_held_report(&app.state, scope, report);
                        let source = if app.demo { None } else { bp.cloud_conflict.bind_held_copy(&app.state, scope, &dir, &report) };
                        if app.demo || source.is_some() {
                            bp.cloud_conflict.sync_launch_hold(owner, Some((app_id, dir, report, args, drive)), frame);
                            if let Some(session) = bp.cloud_conflict.session.as_mut() {
                                session.origin = Some(scope);
                                session.login_epoch = epoch;
                                session.held_copy = source;
                            }
                        } else {
                            bp.cloud_conflict.retire_changed_copy(frame);
                            if bp.cloud_conflict.unavailable_hold != Some(scope) {
                                bp.cloud_conflict.unavailable_hold = Some(scope);
                                actions.push(extensions::Action::Toast(t!("The selected game installation is unavailable.").into()));
                            }
                        }
                    }
                    Ok(None) | Err(_) => {
                        bp.cloud_conflict.forget_held_copy(&report);
                        bp.cloud_conflict.retire_changed_copy(frame);
                        if bp.cloud_conflict.unavailable_hold != Some(scope) {
                            bp.cloud_conflict.unavailable_hold = Some(scope);
                            actions.push(extensions::Action::Toast(t!("The selected game installation is unavailable.").into()));
                        }
                    }
                }
            } else { bp.cloud_conflict.sync_launch_hold(owner, None, frame); }
        } else { bp.cloud_conflict.sync_launch_hold(owner, None, frame); }

        // Renew only a still-current, scoped manual copy before the old
        // token is retired. A generic AppID-only report still closes it.
        if bp.cloud_conflict.session.as_ref().is_some_and(|s| {
            s.manual_copy.is_some() && manual_copy_current(bp, app, s)
        }) {
            if let Some(s) = bp.cloud_conflict.session.as_mut() {
                s.refresh_current_manual_report(&app.state, frame);
            }
        }
        let session_valid = bp.cloud_conflict.session.as_ref().is_none_or(|s|
            s.resolving.as_ref().is_some_and(|r| r.action == ConflictAction::CheckAgain)
            || verified_origin(&app.state, &s.report) == Some(s.origin));
        if !session_valid { bp.cloud_conflict.close(); }
        let source = bp.cloud_conflict.session.as_ref().and_then(|s| s.manual_copy.clone());
        bp.cloud_conflict.revalidate(frame, owner, live, |id| app.state.cloud_syncing.contains(&id),
            app.state.playing, app.state.launching, |id| {
                if let Some((source, read, _)) = &source {
                    return (source.app_id() == id).then(|| app.state.cloud_report_for(source, *read)).flatten();
                }
                app.state.cloud.get(&id)
            });
    }

    if let Some(session) = bp.cloud_conflict.session.as_ref() {
        if let Some(scope) = session.origin {
            let watch = session.watch.clone();
            let cancel_wait = session.hold_cancel;
            let rejected = session.hold_cancel_rejected;
            screens::with_library(app, actions, |lib, _|
                lib.remember_scoped_cloud_work(scope, &session.report, watch, cancel_wait, rejected));
        }
    }
    bp.cloud_conflict.finish_sync(had_review, frame);
    if bp.cloud_conflict.is_open() {
        bp.menu = None;
        bp.quick_access = None;
    }
}

/// Pointer fallback cannot stack with a hardware action/selection; an
/// unambiguous click on Cancel may still veto a proposed confirmation.
fn apply_review_pointer(
    session: &mut ReviewSession,
    hardware: Option<ConflictAction>,
    hardware_activation: bool,
    clicked: Option<ReviewControl>,
    frame: u64,
) -> Option<ConflictAction> {
    if clicked == Some(ReviewControl::Action(ConflictAction::Cancel)) && session.armed(frame)
        && session.control_enabled(ReviewControl::Action(ConflictAction::Cancel))
    {
        return session.cancel_presented_choice();
    }
    if hardware.is_some() || hardware_activation {
        return hardware;
    }
    clicked.and_then(|control| session.click_control(control, frame))
}

// An affirmative action must refer to the actual fully visible, translated
// target from the reviewed card, not a final-position or partially clipped hit.
fn review_fully_visible(rect: Rect, clip: Rect) -> bool {
    rect.is_finite() && clip.is_finite() && rect.is_positive() && rect.intersect(clip) == rect
}

struct ReviewBody {
    reading: Rect,
    source_strip: Option<Rect>,
}

/// Reserve the footer before sizing the reading viewport. If text and the
/// first file row cannot both fit, keep the two source targets separately
/// visible above the footer while the metadata scrolls.
#[cfg(test)]
fn review_body(inner: Rect, top: f32, footer_top: f32, gap: f32, min_reading_h: f32, source_h: f32) -> ReviewBody {
    review_body_scroll(inner, top, footer_top, gap, min_reading_h, source_h, false)
}

fn review_body_scroll(
    inner: Rect, top: f32, footer_top: f32, gap: f32, min_reading_h: f32,
    source_h: f32, force_scroll: bool,
) -> ReviewBody {
    let top = top.min(inner.bottom());
    let bottom = (footer_top - gap).max(top);
    let rect = |from, to| Rect::from_min_max(pos2(inner.left(), from), pos2(inner.right(), to));
    if !force_scroll && min_reading_h <= bottom - top {
        ReviewBody { reading: rect(top, bottom), source_strip: None }
    } else {
        let source_top = (bottom - source_h).max(top);
        ReviewBody {
            reading: rect(top, (source_top - gap * 0.5).max(top)),
            source_strip: Some(rect(source_top, bottom)),
        }
    }
}

fn review_scroller(
    ui: &mut Ui, viewport: Rect, id: Id, scroll: i32, page: i8, scale: f32,
    paint_contents: impl FnOnce(&mut Ui),
) {
    let clip = viewport.intersect(ui.clip_rect());
    if !clip.is_positive() { return; }
    let mut body = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(viewport)
        .layout(egui::Layout::top_down(egui::Align::Min)));
    body.set_clip_rect(clip);
    egui::ScrollArea::vertical().id_salt("cloud-review-reading")
        .auto_shrink([false, false]).max_height(viewport.height())
        .show(&mut body, |ui| {
            let delta = (scroll as f32) * (34.0 * scale)
                + modals::review_page_distance(clip, page, scale);
            if delta != 0.0 {
                ui.scroll_with_delta(vec2(0.0, -delta));
            }
            paint_contents(ui);
        });
}

struct ReviewFooterButton {
    control: ReviewControl,
    local: Rect,
    steam_label: Option<Arc<egui::Galley>>,
    label_complete: bool,
}

// This pass's one set of enabled, fully painted targets drives focus, hits
// and navigation. Compute it before painting either the source or footer.
fn painted_review_targets(
    session: &ReviewSession, sources: [(ConflictAction, Rect); 2], source_clip: Rect,
    footer: &[ReviewFooterButton], footer_offset: egui::Vec2, footer_clip: Rect,
    can_show_choice: bool,
) -> Vec<ReviewTarget> {
    let mut targets = Vec::with_capacity(sources.len() + footer.len());
    for (action, rect) in sources {
        let control = ReviewControl::Action(action);
        if can_show_choice && session.control_enabled(control) && review_fully_visible(rect, source_clip) {
            targets.push((control, rect));
        }
    }
    for button in footer {
        let rect = button.local.translate(footer_offset);
        if (can_show_choice || button.control.safe_without_comparison())
            && button.label_complete && session.control_enabled(button.control)
            && review_fully_visible(rect, footer_clip) {
            targets.push((button.control, rect));
        }
    }
    targets
}

fn review_footer_ink(galley: &egui::Galley) -> Rect {
    if galley.mesh_bounds.is_finite() && galley.mesh_bounds.is_positive() {
        galley.rect.union(galley.mesh_bounds)
    } else {
        galley.rect
    }
}

struct ReviewGameName {
    galley: Arc<egui::Galley>,
    offset: egui::Vec2,
    header_h: f32,
}

impl ReviewGameName {
    fn measure(p: &egui::Painter, name: &str, inner_w: f32, s: f32, text_s: f32) -> Self {
        let offset = vec2(44.0 * s, 36.0 * s);
        let name: String = name
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let mut job = egui::text::LayoutJob::default();
        job.append(
            &name,
            0.0,
            egui::TextFormat {
                font_id: w::font_semibold(18.0 * text_s),
                color: Color32::PLACEHOLDER,
                ..Default::default()
            },
        );
        // Give the game name its own width below the drive badge. Cap
        // unusually long names so they cannot crowd out the review or footer.
        job.wrap.max_width = (inner_w - offset.x - 4.0 * s).max(1.0);
        job.wrap.max_rows = 2;
        job.wrap.break_anywhere = true;
        let galley = p.layout_job(job);
        let header_h = (66.0 * s).max(offset.y + galley.size().y + 8.0 * s);
        Self { galley, offset, header_h }
    }

    fn full_reading(&self, p: &egui::Painter, width: f32, text_s: f32, color: Color32) -> Option<Arc<egui::Galley>> {
        self.galley.elided.then(|| review_wrapped(p, &self.galley.job.text,
            w::font_semibold(18.0 * text_s), color, width))
    }

    fn paint(&self, p: &egui::Painter, top_left: egui::Pos2, color: Color32) {
        p.galley(top_left + self.offset, self.galley.clone(), color);
    }
}

/// Measure the same regular-font glyphs (including the shortcut icon) that
/// will be painted. A wrapped translation owns its full row height; the hit
/// rectangle cannot outlive the shown text or borrow space from another row.
fn measure_review_footer(
    ui: &Ui, controls: &[(ReviewControl, &str)], width: f32, s: f32, text_s: f32, steam: bool,
) -> (Vec<ReviewFooterButton>, f32) {
    let nominal = (if steam { zoo::BUTTON_HEIGHT_CSS * s } else { 54.0 * s }).max(44.0);
    let gap = if steam { zoo::MODAL_BUTTON_ROW_GAP_CSS * s } else { 12.0 * s };
    let mut buttons = Vec::with_capacity(controls.len());
    let mut x = 0.0_f32;
    let mut y = 0.0_f32;
    let mut row_height = 0.0_f32;
    for &(control, label) in controls {
        let legacy_width = paint::pill_width(ui, true, label, s * 0.88);
        let mut bw = legacy_width.min(width);
        let mut height = nominal;
        let mut galley = None;
        let mut complete = true;
        if steam || text_s != s || legacy_width > width {
            let scale = s.clamp(0.5, 4.0);
            let font_scale = text_s.clamp(0.5, 4.0);
            let text = format!("{}  {label}", control.icon());
            let font = w::font(16.0 * font_scale);
            let no_wrap = ui.painter().layout_no_wrap(text.clone(), font.clone(), Color32::PLACEHOLDER);
            bw = legacy_width.max(review_footer_ink(&no_wrap).width()
                + 2.0 * zoo::BUTTON_PAD_X_CSS * scale).ceil().min(width);
            let pad_x = (zoo::BUTTON_PAD_X_CSS * scale).min(bw * 0.25);
            let pad_y = zoo::BUTTON_PAD_Y_CSS * scale;
            let mut job = egui::text::LayoutJob::default();
            job.halign = egui::Align::Center;
            job.append(&text, 0.0, egui::TextFormat {
                font_id: font, color: Color32::PLACEHOLDER,
                line_height: Some(20.0 * font_scale), ..Default::default()
            });
            let room = (bw - 2.0 * pad_x).max(1.0);
            job.wrap.max_width = (room - 1.0).max(1.0);
            job.wrap.break_anywhere = true;
            let measured = ui.painter().layout_job(job);
            let ink = review_footer_ink(&measured);
            height = nominal.max(ink.height() + 2.0 * pad_y).ceil();
            // At pathological tiny sizes a glyph may itself exceed the
            // available space. Never register an unseen affirmative action.
            complete = !measured.elided && measured.text() == text.as_str()
                && ink.is_finite() && ink.width() <= bw && ink.height() <= height;
            galley = Some(measured);
        }
        if x > 0.0 && x + bw > width {
            y += row_height + gap;
            x = 0.0;
            row_height = 0.0;
        }
        let local = Rect::from_min_size(pos2(x, y), vec2(bw, height));
        buttons.push(ReviewFooterButton { control, local, steam_label: galley, label_complete: complete });
        x += bw + gap;
        row_height = row_height.max(height);
    }
    (buttons, y + row_height)
}

fn review_footer_budget(card_height: f32, inner_pad: f32, header_height: f32,
    warning_height: f32, source_height: f32, s: f32) -> f32 {
    (card_height - 2.0 * inner_pad - header_height - warning_height
        - source_height - 48.0 * s).max(0.0)
}

/// When the full footer cannot fit, keep only fully legible recovery
/// controls. Never take extra space away from the comparison just to show Retry.
fn fit_review_footer(ui: &Ui, controls: &[(ReviewControl, &str)], width: f32, s: f32,
    text_s: f32, steam: bool, height_budget: f32, cancel_budget: f32) -> (Vec<ReviewFooterButton>, f32, bool) {
    let (buttons, height) = measure_review_footer(ui, controls, width, s, text_s, steam);
    if height <= height_budget {
        return (buttons, height, false);
    }
    let cancel: Vec<_> = controls.iter().copied()
        .filter(|(control, _)| *control == ReviewControl::Action(ConflictAction::Cancel)).collect();
    let (cancel_buttons, cancel_h) = measure_review_footer(ui, &cancel, width, s, text_s, steam);
    let recovery: Vec<_> = controls.iter().copied()
        .filter(|(control, _)| control.safe_without_comparison()).collect();
    if recovery.len() > cancel.len() {
        let (buttons, height) = measure_review_footer(ui, &recovery, width, s, text_s, steam);
        if height <= height_budget.max(cancel_h).min(cancel_budget)
            && buttons.iter().all(|button| button.label_complete) {
            return (buttons, height, true);
        }
    }
    if cancel_h <= cancel_budget {
        (cancel_buttons, cancel_h, true)
    } else {
        (Vec::new(), 0.0, true) // Existing owned fresh Back still cancels.
    }
}

fn paint_review_footer_button(p: &egui::Painter, rect: Rect, galley: Arc<egui::Galley>,
    state: zoo::ZooButtonState, s: f32) {
    let ink = zoo::paint_zoo_button_face(p, rect, state, s);
    let offset = rect.center() - review_footer_ink(&galley).center().to_vec2();
    p.with_clip_rect(rect.intersect(p.clip_rect())).galley(offset, galley, ink);
}

/// The overwrite consequences share the footer's fixed layer, not the
/// scrollable comparison, so they are visible when a choice can be submitted.
fn review_warning_rect(inner: Rect, buttons_top: f32, text: &egui::Galley, s: f32) -> Rect {
    let height = text.size().y.max(20.0 * s) + 10.0 * s;
    Rect::from_min_size(pos2(inner.left(), buttons_top - height), vec2(inner.width(), height))
}

fn compact_review_note_height(note: &egui::Galley, s: f32) -> f32 {
    if note.job.text.is_empty() { 0.0 } else { note.size().y.max(20.0 * s) + 14.0 * s }
}

fn paint_review_note(p: &egui::Painter, at: egui::Pos2, s: f32, icon: &str, text: Arc<egui::Galley>, color: Color32) {
    p.text(at + vec2(0.0, 10.0 * s), Align2::LEFT_CENTER, icon, w::font(18.0 * s), color);
    p.galley(at + vec2(26.0 * s, 0.0), text, color);
}

/// Draw the Big Picture Cloud Save Conflict Review modal overlay and apply any
/// explicit user confirmation.
pub(crate) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    screen: Rect,
    presses: &[(Press, bool)],
) {
    bp.cloud_conflict.initial_conflict_paint = None;
    if bp.cloud_conflict.session.is_none() {
        if bp.cloud_conflict.is_open() { ui.ctx().request_repaint(); }
        return;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let live = (!f.app.demo || crate::demo::mock_cloud_active()) && crate::offline_ui::cloud_live(&f.app.state);
    bp.cloud_conflict.retire_invalid_session(&f.app.state, live);
    if bp.cloud_conflict.session.is_none() {
        // If validity changed after sync_state, this frame still belongs to
        // the retired modal. Drain both affirmative and Back input locally.
        bp.cloud_conflict.finish_sync(true, frame);
        ui.ctx().request_repaint();
        return;
    }
    if bp.cloud_conflict.session.as_ref().is_some_and(|s| !manual_copy_current(bp, f.app, s)) {
        bp.cloud_conflict.retire_changed_copy(frame);
        ui.ctx().request_repaint();
        return;
    }
    let window_focused = handoff::focused(ui.ctx()) && !bp.launch_dialog
        && !bp.is_lock_screen_active() && !f.app.exiting;
    let input_pass = ui.ctx().current_pass_index() == 0;
    let input_visible = window_focused && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99;
    let nav_sounds = bp.nav_sound_policy(f.app);
    let page_visit = bp.page_focus_epoch;
    // Geometry is the same manual/DPI scale as Frame; accessibility text
    // is independent, and must reach both measuring and actual paint.
    let s = f.s.min((screen.width() / 700.0).max(0.1)).min((screen.height() / 620.0).max(0.1));
    let text_s = s * bp.settings.ensure_accessibility_loaded().ui_text_scale_factor();

    let Some(session) = bp.cloud_conflict.session.as_mut() else { return };
    let now = std::time::Instant::now();
    let pointer_allowed = input_pass && ui.input(|i| session.observe_pointer_projection(&i.raw.events));
    session.observe_presentation(frame, input_visible);
    if input_visible && input_pass {
        session.observe_held_cancel_timeout(&f.app.state, now, frame);
    }
    if session.observe_input_scope(frame, page_visit, f.app.state.steam_id, f.app.state.launch_epoch) {
        ui.ctx().request_repaint();
    }
    session.retire_stale_source(frame);
    if input_pass && input_visible {
        session.observe_layout_scope(screen, s, text_s, ui.ctx().pixels_per_point(), frame);
    }
    if session.observe_family_state(&f.app.state, frame).is_some() {
        super::identity::request_family_display_repaint(ui.ctx(), &f.app.state, session.app_id);
    }
    let armed = session.armed(frame);
    // Capture Back ownership after session/scope/actor fences but before
    // the presentation can retire affirmative controls for clipping. A
    // fresh physical B may still leave the same foreground review.
    let owned_back = input_visible && input_pass && armed;
    if session.manual_retry.is_some() || session.active_held_retry().is_some_and(HeldRefresh::pending) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    if !armed {
        ui.ctx().request_repaint();
    }
    // No hardware action is chosen until the presentation gate and actual
    // control rectangles have been established.
    if !session.control_enabled(session.focused_control()) {
        session.reset_focus();
    }
    let footer = session.footer_controls();
    let hardware_activation = presses.iter()
        .any(|&(press, _)| matches!(press, Press::A | Press::B | Press::Move(_))
            || matches!(press, Press::Scroll(n) if n != 0));
    let pointer_focus = window_focused && input_pass && armed && !hardware_activation
        && ui.input(|i| i.pointer.delta().length_sq() > 0.0);
    let mut clicked = None;
    let summary = session.summary();
    let app_id = session.app_id;
    let game_name = f
        .app
        .state
        .app_name(app_id)
        .map(str::to_owned)
        .or_else(|| {
            f.app
                .local
                .games
                .iter()
                .find(|g| g.app_id == app_id)
                .map(|g| g.name.clone())
        })
        .unwrap_or_else(|| format!("App {app_id}"));

    let steam_skin = f.is_steam_skin();
    let steam_theme = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let t = steam_theme.as_ref().unwrap_or(&f.t);
    // A clipped child UI owns the scrollable rows; the action bar keeps its
    // independent controller focus and never scrolls off the card.
    let mut files_ui = ui.new_child(egui::UiBuilder::new().id_salt(("cloud-review-file-view", app_id)));
    let p = ui.painter();

    // Dim full screen behind the review card (SteamGameMode paints scrim + blur
    // + `#0e141b` D01 card via `zoo::paint_d01_modal_shell` below).
    if !steam_skin {
        p.rect_filled(screen, 0.0, Color32::from_black_alpha(204));
    }

    let max_card_w = (screen.width() - 2.0 * f.pad).max(320.0 * s);
    let card_w = if steam_skin {
        cloud_review_width(screen.width(), f.pad, s)
    } else { max_card_w.min(980.0 * s) };
    let inner_pad = 28.0 * s;
    let inner_w = (card_w - inner_pad * 2.0).max(1.0);
    let max_files = if screen.height() >= 840.0 * s { 4 } else { 3 };
    let (ideal_files, ideal_extra) = preview_conflicts(session.report.conflicts.len(), max_files);

    // Pre-measure action button rows so the card height and file-list clamp
    // reserve exact room and never overlap the bottom action buttons.
    let footer_labels: Vec<_> = footer.iter().map(|&control| {
        let label = if control == ReviewControl::Action(ConflictAction::Cancel) {
            session.cancel_label()
        } else { control.label() };
        (control, label)
    }).collect();
    // Compute card layout height cleanly for Deck (1280x800) and desktop monitors.
    let game_name = ReviewGameName::measure(p, &game_name, inner_w, s, text_s);
    let header_h = game_name.header_h;
    let max_card_h = (screen.height() - 64.0 * s).max(400.0 * s);

    let upload_warning = t!("Check that these saves belong to this account. Uploading local saves can replace files in Steam Cloud.");
    let warning_text = if summary.can_use_cloud {
        let backup = if summary.cloud_file_count < summary.local_file_count {
            t!("Cloud restore backs up files it replaces. Files found only on this device stay here and are not uploaded.")
        } else {
            t!("Before overwriting local saves, Aurora copies conflicting files to a timestamped rollback backup.")
        };
        format!("{upload_warning}\n{backup}")
    } else {
        upload_warning.to_owned()
    };
    let warning = review_wrapped(p, &warning_text, w::font(15.5 * text_s), t.text, inner_w - 26.0 * s);
    let warning_h = warning.size().y.max(20.0 * s) + 10.0 * s;
    let gap = if steam_skin { zoo::MODAL_DUAL_COLUMN_GAP_CSS * s } else { 16.0 * s };
    let col_w = ((inner_w - gap) / 2.0).max(1.0);
    let narrow_comparison = stack_review_comparison(inner_w, gap, text_s);
    let cloud_files = summary.cloud_files_label();
    let (local_size_text, cloud_size_text) = summary.size_labels();
    let local_metadata = [
        (t!("Files"), file_count_label(summary.local_file_count)),
        (t!("Modified"), timestamp_label(summary.local_latest_time)),
        (t!("Total size"), local_size_text),
        (t!("Drive location"), summary.drive.label().to_string()),
    ];
    let cloud_metadata = [
        (t!("Files"), cloud_files), (t!("Modified"), timestamp_label(summary.cloud_latest_time)),
        (t!("Total size"), cloud_size_text), (t!("Storage"), t!("Steam Cloud").to_string()),
    ];
    let cloud_title = t!("Cloud saves");
    let local_title = t!("Local saves");
    let local_meta = ReviewMetaCard::measure(p, t, s, text_s, col_w, local_title, &local_metadata);
    let cloud_meta = ReviewMetaCard::measure(p, t, s, text_s, col_w, cloud_title, &cloud_metadata);
    let compare_h = local_meta.height.max(cloud_meta.height);
    let compact_titles = [cloud_title, local_title].map(|title|
        review_wrapped(p, title, w::font_bold(17.0 * text_s), Color32::PLACEHOLDER, col_w - 50.0 * s));
    let compact_source_h = compact_titles.iter().map(|title| title.size().y + 16.0 * s)
        .fold((38.0 * s).max(44.0), f32::max);
    // Start with measured warning and source geometry, not a nominal 40px.
    // A wrapped footer must leave room for both sources and a scroll viewport.
    let footer_budget = review_footer_budget(max_card_h, inner_pad, header_h, warning_h, compact_source_h, s);
    let cancel_budget = (max_card_h - 2.0 * inner_pad - header_h).max(0.0);
    let (footer_buttons, needed_btn_h, footer_recovery_only) =
        fit_review_footer(ui, &footer_labels, inner_w, s, text_s, steam_skin, footer_budget, cancel_budget);
    let file_row_h = first_conflict_height(&mut files_ui, &session.report, &session.reading, inner_w, text_s);
    let extra_row_h = 24.0 * s;
    let files_block_pad = 12.0 * s;
    let files_block_h = if ideal_files > 0 {
        ideal_files as f32 * file_row_h + if ideal_extra > 0 { extra_row_h } else { 0.0 } + files_block_pad
    } else {
        0.0
    };
    let (mut note_icon, note_text, mut note_color): (&str, std::borrow::Cow<'_, str>, Color32) =
        if session.hold_cancel_failed || session.hold_cancel_rejected || session.hold_cancel.is_some() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            let msg = if session.hold_cancel_failed {
                t!("Cancellation could not be sent. The launch has not been confirmed cancelled.")
            } else if session.hold_cancel_rejected {
                t!("Cancellation was rejected. The launch has not been confirmed cancelled.")
            } else if session.held_cancel_is_late(now) {
                t!("Cancellation has not been confirmed. The launch may still be pending.")
            } else { t!("Waiting for cancellation confirmation…") };
            (icons::REFRESH, std::borrow::Cow::Borrowed(msg), t.away)
        } else if let Some((message, problem)) = session.recheck_notice(std::time::Instant::now()) {
            (if problem { icons::WARNING } else { icons::REFRESH },
                std::borrow::Cow::Borrowed(message), if problem { t.away } else { t.accent })
        } else if let Some(watch)=&session.watch{
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            (icons::REFRESH,std::borrow::Cow::Borrowed(watch.note()),if watch.failed(){t.away}else{t.accent})
        } else if let Some(res) = &session.resolving {
            if let Some(err) = &res.error {
                (icons::WARNING, std::borrow::Cow::Borrowed(err.as_str()), t.away)
            } else {
                ui.ctx().request_repaint();
                let msg = match res.action {
                    ConflictAction::UseCloudWithBackup => {
                        t!("Backing up local saves and downloading from Steam Cloud…")
                    }
                    ConflictAction::KeepLocalUpload => t!("Uploading local saves to Steam Cloud…"),
                    _ => t!("Syncing…"),
                };
                (icons::REFRESH, std::borrow::Cow::Borrowed(msg), t.accent)
            }
        } else if summary.cloud_pair_incomplete {
            // Do not tell the user that a missing asynchronous listing is
            // proof that there is no cloud copy to compare.
            (icons::WARNING, std::borrow::Cow::Borrowed(issue_reason(client::cloud::CloudIssue::ReviewChanged)), t.away)
        } else if summary.can_use_cloud {
            let (icon, msg, warning) = restore_space_notice(session.report.restore_space());
            (icon, msg, if warning { t.away } else { t.text_dim })
        } else {
            (
                icons::WARNING,
                std::borrow::Cow::Borrowed(t!(
                    "Some conflicting files have no cloud copy. Review them before uploading, or cancel to leave saves untouched."
                )),
                t.away,
            )
        };
    let note_text = if let Some(reason)=session.family_block_note() {
        note_icon=icons::WARNING;
        note_color=t.away;
        if note_text.is_empty(){reason.to_owned()} else {format!("{reason}\n{note_text}")}
    } else if session.held_launch.is_some() && session.watch.is_none() && session.hold_cancel.is_none()
        && !session.active_held_retry().is_some_and(HeldRefresh::clean) {
        if note_text.is_empty() { scoped_bypass_reason().to_owned() }
        else { format!("{}\n{}", note_text, scoped_bypass_reason()) }
    } else { note_text.into_owned() };
    let note_text = if session.report.review_changed && session.watch.is_none() && session.resolving.is_none() {
        let changed = issue_reason(client::cloud::CloudIssue::ReviewChanged);
        if note_text.is_empty() { changed.to_owned() } else { format!("{changed}\n{note_text}") }
    } else { note_text };
    let note_galley = review_wrapped(p, &note_text, w::font(15.5 * text_s), note_color, inner_w - 26.0 * s);
    let backup_note_h = if note_text.is_empty() { 0.0 } else { note_galley.size().y.max(20.0 * s) + 6.0 * s };
    let file_gap = if ideal_files > 0 { 6.0 * s } else { 0.0 };
    let full_title_h = game_name.full_reading(p, inner_w, text_s, t.text_dim)
        .map_or(0.0, |name| name.size().y + 8.0 * s + compact_source_h);
    let fixed_read_h = compare_h + 14.0 * s + backup_note_h + full_title_h;
    let total_h = (inner_pad * 2.0 + header_h + fixed_read_h + files_block_h + file_gap
        + 16.0 * s + warning_h + needed_btn_h).min(max_card_h);

    let mut card = Rect::from_center_size(
        pos2(screen.center().x, screen.center().y - 16.0 * s),
        vec2(card_w, total_h),
    );
    let active = input_visible && review_fully_visible(card, screen.intersect(ui.clip_rect()))
        && f.app.state.steam_id == session.owner
        && (session.login_epoch == 0 || f.app.state.launch_epoch == session.login_epoch);
    if !active && input_visible {
        session.reset_controls(frame);
    }
    let identity = session.presentation_identity(page_visit, f.app.state.steam_id,
        f.app.state.launch_epoch, card, s, active).with((header_h.to_bits(), text_s.to_bits()));
    let mut entrance = None;
    let mut ready = !steam_skin && active;
    if steam_skin {
        let (shown, _, guard) = zoo::paint_d01_entrance_gated(ui, screen, card, s,
            active, identity, true, 1.0);
        card = shown;
        ready = active && guard.confirmation_allowed() && review_fully_visible(card, screen.intersect(ui.clip_rect()));
        // Keep the guard through the complete actual content and footer, so
        // the shell, rows, warning and controls fade together as one object.
        entrance = Some(guard);
    } else {
        let card_r = paint::radius(18.0 * s);
        paint::shadow(p, card, 18.0 * s, s, 0.9, Color32::from_black_alpha(220));
        p.rect_filled(card, card_r, t.raised);
        p.rect_stroke(
            card,
            card_r,
            Stroke::new(1.5 * s, t.away.gamma_multiply(0.65)),
            StrokeKind::Inside,
        );
    }

    let ready = input_visible && input_pass && armed && ready && !ui.ctx().will_discard();
    let inner = card.shrink(inner_pad);
    let buttons_top = (inner.bottom() - needed_btn_h).max(inner.top());
    let warning_rect = review_warning_rect(inner, buttons_top, &warning, s);
    let body = review_body_scroll(inner, inner.top() + header_h, warning_rect.top(), 16.0 * s,
        fixed_read_h + if ideal_files > 0 { file_row_h + file_gap } else { 0.0 },
        compact_source_h, game_name.galley.elided || narrow_comparison);
    let reading_id = session.reading_id();
    let control_identity = identity.with(body.source_strip.is_some());
    let modal_clip = card.intersect(screen).intersect(ui.clip_rect());
    let warning_visible = !warning.elided
        && review_footer_ink(&warning).width() <= inner.width() - 26.0 * s
        && review_fully_visible(warning_rect, inner.intersect(modal_clip));
    let reading_visible = body.reading.height() >= 24.0 * s && review_fully_visible(body.reading, modal_clip);
    let titles_fit = compact_titles.iter().all(|g| !g.elided
        && review_footer_ink(g).width() <= col_w - 48.0 * s);
    let can_show_choice = warning_visible && reading_visible && !footer_recovery_only
        && (body.source_strip.is_none() || titles_fit);
    // A reflow that hides the comparison or the overwrite warning cannot
    // preserve the affirmative highlight for a later, newly visible visit.
    if !can_show_choice && session.pending_source.is_some() {
        session.reset_controls(frame);
        ui.ctx().request_repaint();
    }
    let scroll = if ready {
        presses.iter().filter_map(|&(press, _)| match press {
            Press::Scroll(n) => Some(i32::from(n)),
            _ => None,
        }).fold(0_i32, i32::saturating_add)
    } else { 0 };
    let page = if steam_skin && ready && !presses.iter().any(|&(press, _)| press == Press::B) {
        modals::review_page_key(ui)
    } else { 0 };
    let y = inner.top();

    // ---- Header + Drive Location badge ----
    let header_clip = Rect::from_min_max(inner.min, pos2(inner.right(), body.reading.top()));
    let p = &p.with_clip_rect(header_clip.intersect(modal_clip));
    let badge_text = format!("{}  {}", icons::DRIVES, summary.drive.label());
    let badge_bg = match summary.drive {
        DriveLocation::Internal => t.accent.gamma_multiply(0.22),
        DriveLocation::SdCard => t.away.gamma_multiply(0.24),
    };
    let badge_fg = match summary.drive {
        DriveLocation::Internal => t.accent,
        DriveLocation::SdCard => t.away,
    };
    let drive_badge = paint::badge(
        p,
        pos2(inner.right(), y + 18.0 * s),
        Align2::RIGHT_CENTER,
        &badge_text,
        s * 1.05,
        badge_bg,
        badge_fg,
    );

    p.text(
        pos2(inner.left(), y + 18.0 * s),
        Align2::LEFT_CENTER,
        icons::WARNING,
        w::font(32.0 * s),
        t.away,
    );
    let title_x = inner.left() + 44.0 * s;
    let title_w = (drive_badge.left() - title_x - 16.0 * s).max(1.0);
    paint::line(
        p,
        pos2(title_x, y + 4.0 * s),
        Align2::LEFT_TOP,
        t!("Steam Cloud conflict"),
        w::font_bold(26.0 * s),
        t.text,
        title_w,
    );
    game_name.paint(p, inner.min, t.text_dim);
    let cloud_available = session.can_apply(ConflictAction::UseCloudWithBackup);
    let cloud_accent = if !cloud_available { t.away }
        else if steam_skin { super::steam_skin::SpPalette::BLUE_8 } else { t.accent_2 };
    let local_accent = if steam_skin { super::steam_skin::SpPalette::BLUE_8 } else { t.accent };
    let in_scroll_view = body.source_strip.is_some();

    if in_scroll_view {
        // One reading surface, with no buttons or nested scrolling. Reflow to
        // the width actually offered by egui (including a reserved scrollbar).
        files_ui.set_clip_rect(modal_clip);
        review_scroller(&mut files_ui, body.reading, reading_id, scroll, page, s, |ui| {
            let width = ui.available_width().max(1.0);
            let stacked = stack_review_comparison(width, gap, text_s);
            let card_width = if stacked { width } else { ((width - gap) / 2.0).max(1.0) };
            let note = review_wrapped(ui.painter(), &note_text, w::font(15.5 * text_s), note_color, width - 26.0 * s);
            let cloud = ReviewMetaCard::measure(ui.painter(), t, s, text_s, card_width, cloud_title, &cloud_metadata);
            let local = ReviewMetaCard::measure(ui.painter(), t, s, text_s, card_width, local_title, &local_metadata);
            let (cloud_rect, local_rect) = reading_comparison_cards(
                card_width, gap, cloud.height, local.height, stacked,
            );
            let compare = local_rect.bottom();
            let full_name = game_name.full_reading(ui.painter(), width, text_s, t.text_dim);
            let note_y = full_name.as_ref().map_or(0.0, |name| name.size().y + 8.0 * s);
            let compare_y = note_y + compact_review_note_height(&note, s);
            let prefix_h = compare_y + compare + 8.0 * s;
            let (_, rect) = ui.allocate_space(vec2(width, prefix_h));
            let p = ui.painter();
            if let Some(name) = full_name {
                p.galley(rect.min, name, t.text_dim);
            }
            if !note_text.is_empty() {
                paint_review_note(p, rect.min + vec2(0.0, note_y), s, note_icon, note, note_color);
            }
            let offset = rect.min.to_vec2() + vec2(0.0, compare_y);
            cloud.paint(p, t, s, steam_skin, cloud_rect.translate(offset), icons::CLOUD_CHECK, cloud_accent);
            local.paint(p, t, s, steam_skin, local_rect.translate(offset), icons::DESKTOP, local_accent);
            session.reading.reflow(true, width, text_s, prefix_h);
            paint_conflict_content(ui, &session.report, &mut session.reading, text_s, t.text, t.text_dim, t.accent);
        });
    }

    // Compact reading mode keeps source selectors separate from scrollable
    // metadata. Otherwise the complete comparison cards remain the targets.
    let (source_top, source_h, source_bounds) = if let Some(strip) = body.source_strip {
        (strip.top(), compact_source_h, strip)
    } else {
        (body.reading.top(), compare_h, body.reading)
    };
    let source_clip = source_bounds.intersect(modal_clip);
    let p = &ui.painter().with_clip_rect(source_clip);
    let cloud_rect = Rect::from_min_size(pos2(inner.left(), source_top), vec2(col_w, source_h));
    let local_rect = cloud_rect.translate(vec2(col_w + gap, 0.0));
    let source_cards = [
        (ConflictAction::UseCloudWithBackup, cloud_rect, icons::CLOUD_CHECK, &cloud_meta, cloud_accent),
        (ConflictAction::KeepLocalUpload, local_rect, icons::DESKTOP, &local_meta, local_accent),
    ];
    let footer_offset = vec2(inner.left(), buttons_top);
    let footer_clip = inner.intersect(modal_clip);
    let visible_targets = painted_review_targets(session,
        [(ConflictAction::UseCloudWithBackup, cloud_rect), (ConflictAction::KeepLocalUpload, local_rect)],
        source_clip, &footer_buttons, footer_offset, footer_clip, can_show_choice);
    let painted = ReviewPresentation::Painted(&visible_targets);
    let recovered = active && !ui.ctx().will_discard() && session.reconcile_painted_focus(&visible_targets);
    if recovered { ui.ctx().request_repaint(); }
    // This is a presentation change, not a user move to Cancel. Drain stale
    // confirmation/click on this pass; fresh Back retains its explicit veto.
    let ready = ready && !recovered;
    for (i, (action, rect, icon, meta, accent)) in source_cards.into_iter().enumerate() {
        let control = ReviewControl::Action(action);
        let radius = paint::radius(if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 12.0 * s });
        let visible = painted.contains(control);
        if in_scroll_view {
            if steam_skin { zoo::paint_field_card(p, rect, false, s); }
            else { p.rect_filled(rect, radius, t.surface); }
            let icon_color = if visible { accent } else { accent.gamma_multiply(0.55) };
            let text_color = if visible { t.text } else { t.text_dim.gamma_multiply(0.65) };
            p.text(pos2(rect.left() + 14.0 * s, rect.center().y), Align2::LEFT_CENTER,
                icon, w::font(19.0 * s), icon_color);
            let title = &compact_titles[i];
            p.galley(pos2(rect.left() + 42.0 * s, rect.center().y - title.size().y / 2.0),
                title.clone(), text_color);
        } else {
            meta.paint(p, t, s, steam_skin, rect, icon, accent);
        }
        if ready && visible && pointer_allowed {
            let response = ui.interact(rect, session.pointer_control_id(control_identity, control, rect), Sense::click());
            if pointer_focus && response.hovered() {
                session.focus_control_pointer(control, armed);
            }
            if response.clicked() { clicked = Some(control); }
        }
        if session.selected_source() == Some(action) {
            p.rect_stroke(rect.shrink(2.0 * s), radius, Stroke::new(3.0 * s, accent), StrokeKind::Inside);
        }
        if visible && session.focused_control() == control {
            p.rect_stroke(rect, radius, Stroke::new(2.0 * s, t.text), StrokeKind::Inside);
        }
    }

    if !in_scroll_view {
        // Only the file list scrolls in the normal layout. The fit test above
        // also reserves every wrapped note line plus the gap after the list.
        let mut y = local_rect.bottom() + 14.0 * s;
        let avail_files_h = (body.reading.bottom() - backup_note_h - y - file_gap).max(0.0);
        let (shown_files, extra_files) = clamp_visible_conflicts(
            session.report.conflicts.len(), max_files, avail_files_h, file_row_h, extra_row_h, files_block_pad,
        );
        if ideal_files > 0 && avail_files_h > 1.0 {
            let ideal = shown_files as f32 * file_row_h + if extra_files > 0 { extra_row_h } else { 0.0 };
            let list_h = ideal.max(file_row_h).min(avail_files_h);
            let clip = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), list_h));
            files_ui.set_clip_rect(body.reading.intersect(modal_clip));
            review_scroller(&mut files_ui, clip, reading_id, scroll, page, s, |ui| {
                session.reading.reflow(false, ui.available_width(), text_s, 0.0);
                paint_conflict_content(ui, &session.report, &mut session.reading, text_s, t.text, t.text_dim, t.accent);
            });
            y += list_h + file_gap;
        }
        if !note_text.is_empty() {
            let note_p = ui.painter().with_clip_rect(body.reading.intersect(modal_clip));
            paint_review_note(&note_p, pos2(inner.left(), y), s, note_icon, note_galley, note_color);
        }
    }
    if warning_visible {
        let warning_p = ui.painter().with_clip_rect(warning_rect.intersect(modal_clip));
        paint_review_note(&warning_p, warning_rect.min, s, icons::WARNING, warning, t.text);
    }

    // ---- Independent Continue / Cancel footer (Cancel focused by default) ----
    for button in footer_buttons {
        let control = button.control;
        let cancel = control == ReviewControl::Action(ConflictAction::Cancel);
        let label = if cancel { session.cancel_label() } else { control.label() };
        let enabled = painted.contains(control);
        let rect = button.local.translate(footer_offset);
        if !review_fully_visible(rect, footer_clip) { continue; }
        let response = (ready && enabled && pointer_allowed).then(|| {
            ui.interact(rect, session.pointer_control_id(control_identity, control, rect), Sense::click())
        });
        let hovered = response.as_ref().is_some_and(|response| response.hovered());
        if pointer_focus && hovered {
            session.focus_control_pointer(control, armed);
        }
        let is_focused = enabled && session.focused_control() == control;
        let hit = Hit {
            focused: is_focused,
            activated: false,
            glow: if is_focused { 1.0 } else if hovered { 0.45 } else { 0.0 },
            response: None,
        };
        if let Some(galley) = button.steam_label {
            let state = if !enabled {
                zoo::ZooButtonState::Disabled
            } else if is_focused {
                zoo::ZooButtonState::Focused
            } else if control == ReviewControl::Continue {
                zoo::ZooButtonState::PrimaryBlue
            } else {
                zoo::ZooButtonState::Idle
            };
            paint_review_footer_button(ui.painter(), rect, galley, state, s);
        } else if !enabled {
            ui.painter().rect_filled(rect, paint::radius(zoo::CARD_RADIUS_CSS * s), t.surface);
            paint::line(ui.painter(), rect.center(), Align2::CENTER_CENTER, label, w::font_semibold(17.0 * s),
                t.text_dim.gamma_multiply(0.65), (rect.width() - 14.0 * s).max(1.0));
        } else {
            let drawn = paint::pill(ui, t, rect, Some(control.icon()), label, control.kind(), &hit, s * 0.88, None);
            if is_focused {
                ui.painter().rect_stroke(
                    drawn.expand(4.0 * s),
                    paint::radius(drawn.height() / 2.0 + 4.0 * s),
                    Stroke::new(3.0 * s, t.accent),
                    StrokeKind::Outside,
                );
            }
        }
        if response.is_some_and(|response| response.clicked()) {
            // A click registers exactly one control. Cancel is the only veto.
            if clicked.is_none() || control == ReviewControl::Action(ConflictAction::Cancel) {
                clicked = Some(control);
            }
        }
    }
    // Fade only the actual modal paint range and let the end-pass observer
    // credit it; no affirmative input is deferred or retried after discard.
    drop(entrance);
    let discarded = ui.ctx().will_discard();
    // Record only a current, foreground, actually painted manual comparison.
    // A Back on this pass may retire the session, but must not cause a
    // duplicate toast for the comparison it just acknowledged.
    if !discarded && active && review_fully_visible(card, screen.intersect(ui.clip_rect()))
        && session.origin.is_none() && session.login_epoch == f.app.state.launch_epoch
        && verified_origin(&f.app.state, &session.report) == Some(None)
        && let Some(review) = session.report.review.as_ref()
        && let Some(stamp) = f.app.state.cloud_readout_stamp(session.app_id)
        && let Some(key) = crate::builtin::library::InitialCloudConflictKey::current(
            &f.app.state, session.owner, session.login_epoch, session.app_id, stamp.quota_read, review)
    {
        bp.cloud_conflict.initial_conflict_paint = Some((frame, ui.ctx().current_pass_index() as u64, key));
    }
    if discarded { session.reset_controls(frame); }
    let ready = ready && !discarded;
    let hardware = if input_visible && input_pass && !discarded {
        session.route_review_press_in_presentation(presses, frame, owned_back, ready && page == 0,
            painted, || {
                nav_sound::play_with_policy(Cue::FocusMove, nav_sounds);
            })
    } else { None };
    let clicked = if ready { clicked } else { None };
    // Keep the existing Back/Cancel veto. Paging cannot stage a source or
    // spend a coincident affirmative release or click.
    let chosen = apply_review_pointer(session, hardware, hardware_activation || page != 0, clicked, frame);
    if clicked.is_some() || hardware_activation || page != 0 {
        ui.ctx().request_repaint();
    }

    if let Some(action) = chosen {
        // Sync state may have changed since the review took focus. Recheck
        // at the actual controller/pointer dispatch, not just when drawing.
        let live = (!f.app.demo || crate::demo::mock_cloud_active()) && crate::offline_ui::cloud_live(&f.app.state);
        if !bp.cloud_conflict.session.as_ref().is_some_and(|s| {
            let idle = !f.app.state.cloud_syncing.contains(&s.app_id)
                && f.app.state.playing != Some(s.app_id) && f.app.state.launching != Some(s.app_id);
            let scoped = verified_origin(&f.app.state, &s.report) == Some(s.origin)
                && s.login_epoch == f.app.state.launch_epoch;
            let current = live && s.owner == f.app.state.steam_id && s.login_epoch == f.app.state.launch_epoch
                && !s.displaced_by_held_review(&f.app.state);
            if action == ConflictAction::Cancel { return current; }
            if !manual_copy_current(bp, f.app, s) { return false; }
            let latest = if let Some((source, read, _)) = &s.manual_copy {
                f.app.state.cloud_report_for(source, *read)
            } else {
                f.app.state.cloud.get(&s.app_id)
            };
            if action == ConflictAction::CheckAgain {
                return current && idle && s.manual_retry.is_none()
                    && s.admits_dispatch(action, f.app.state.steam_id, live, latest.filter(|_| scoped));
            }
            current && scoped && idle && s.admits_dispatch(action, f.app.state.steam_id, live, latest)
                && s.origin.is_none_or(|origin| f.app.state.matches_applied_launch_outcome(
                    &origin, &client::LaunchOutcome::HeldCloudReview))
        }) {
            nav_sound::play_with_policy(Cue::Back, nav_sounds);
            if let Some(session) = bp.cloud_conflict.session.as_mut() {
                session.reset_controls(frame);
            }
            ui.ctx().request_repaint();
            return;
        }
        // Both actual continuation actions must honor the latest same-turn
        // family negative receipt; keep the review and Cancel available.
        if matches!(action, ConflictAction::KeepLocalUpload | ConflictAction::UseCloudWithBackup | ConflictAction::PlayWithoutSyncing) {
            let blocked = bp.cloud_conflict.session.as_ref().and_then(|session| {
                let block = crate::builtin::library::family_cloud_resume_block(&f.app.state, session.origin)?;
                Some((block, block.final_launch_reason(&f.app.state, session.app_id), session.app_id))
            });
            if let Some((block, reason, app_id)) = blocked {
                f.app.toast(f.now, reason, "");
                if let Some(session) = bp.cloud_conflict.session.as_mut() {
                    session.observe_family_block(Some(block), Some(reason), frame);
                    session.reset_controls(frame);
                }
                super::identity::request_family_display_repaint(ui.ctx(), &f.app.state, app_id);
                ui.ctx().request_repaint();
                return;
            }
        }
        let cue = if action == ConflictAction::Cancel {
            Cue::Back
        } else {
            Cue::Confirm
        };
        nav_sound::play_with_policy(cue, nav_sounds);
        match action {
            ConflictAction::Cancel => {
                if let Some(session) = bp.cloud_conflict.background_timed_out_cancel(
                    &f.app.state, std::time::Instant::now(), frame)
                {
                    // Preserve the original cancellation in the shared holder
                    // before retiring foreground. No sender is called here.
                    if let Some(scope) = session.origin {
                        screens::with_library(f.app, f.actions, |lib, _|
                            lib.remember_scoped_cloud_work(scope, &session.report,
                                session.watch, session.hold_cancel, session.hold_cancel_rejected));
                    }
                } else {
                    let mut close = false;
                    if let Some(session) = bp.cloud_conflict.session.as_mut() {
                        if session.hold_cancel.is_some(){ /* wait for the exact actor reply */ }
                        else if session.origin.is_none() && session.watch.as_ref().is_some_and(|watch|
                            watch.can_return_to_manual_review(&f.app.state, &session.report))
                        {
                            // Explicit rejection before admission: return to the same
                            // review with no armed overwrite and no resubmission.
                            session.watch = None;
                            session.resolving = None;
                            session.manual_retry_unsent = false;
                            session.reset_controls(frame);
                        }
                        else if session.active_held_retry().is_some_and(HeldRefresh::clean)
                            || (session.watch.as_ref().is_some_and(ChoiceWatch::rejected_before_admission)&&session.origin.is_some()) {
                            // The actor rejected this ticket before accepting it.
                            // Cancel the original held launch by its own scope, never
                            // silently discard it or send a new launch.
                            let client = &f.app.client;
                            close = !session.request_original_held_cancel(&mut f.app.state,
                                std::time::Instant::now(), |scope| client.try_cancel_held_cloud_launch(scope));
                        } else if let Some(watch) = session.watch.as_mut() {
                            close = watch.close_or_request_cancel(|ticket| f.app.client.try_cancel_cloud_choice(ticket));
                        } else {
                            let client = &f.app.client;
                            close = !session.request_original_held_cancel(&mut f.app.state,
                                std::time::Instant::now(), |scope| client.try_cancel_held_cloud_launch(scope));
                        }
                    }
                    if close {
                        if let Some(session) = bp.cloud_conflict.take() {
                            // Dismiss the presentation, not the pending holder.
                            // A later signed receipt, not this click, retires it.
                            if let (Some(scope), Some(mut watch)) = (session.origin, session.watch) {
                                watch.dismiss_presentation();
                                screens::with_library(f.app, f.actions, |lib, _|
                                    lib.remember_scoped_cloud_work(scope, &session.report, Some(watch),
                                        session.hold_cancel, session.hold_cancel_rejected));
                            }
                        }
                    }
                }
            }
            ConflictAction::CheckAgain => {
                if let Some(session) = bp.cloud_conflict.session.as_mut() {
                    if let Some(scope) = session.origin {
                        // Never route a launch-held retry through the manual or
                        // generic AppID check: that would discard its held offer.
                        let retry = session.held_cancel_scope(&f.app.state).and_then(|live_scope| {
                            let (source, _) = f.app.state.cloud_source_for_manual_review(
                                session.app_id, &session.install_dir, &session.report)?;
                            let request = f.app.client.try_check_held_cloud_copy(
                                source.clone(), live_scope, &session.report)?;
                            Some(HeldRefresh { source, request, scope, began: std::time::Instant::now(), outcome: None })
                        });
                        session.record_held_retry(retry, frame);
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                    } else if let Some((source, _, _)) = &session.manual_copy {
                        let request = f.app.client.try_check_cloud_copy(source.clone());
                        session.record_manual_retry_enqueue(request, std::time::Instant::now(), frame);
                        if request.is_some() {
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                        }
                    } else if let Some(cmd @ client::Command::CloudSync { mode: client::cloud::Mode::Check, .. }) =
                        f.app.state.cloud_recheck_command(session.app_id, session.install_dir.clone())
                    {
                        // Legacy non-held manual reader only. Its terminal
                        // must have a new paired readout turn after this press.
                        session.start_legacy_manual_check(&f.app.state, std::time::Instant::now(), frame);
                        f.app.client.send(cmd);
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                    }
                }
            }
            action @ (ConflictAction::KeepLocalUpload | ConflictAction::UseCloudWithBackup) => {
                if let Some(session) = bp.cloud_conflict.session.as_mut() {
                    let choice = if action == ConflictAction::KeepLocalUpload {
                        client::cloud::ConflictChoice::PerFile { keep_local: conflict_names(&session.report), keep_cloud: vec![] }
                    } else { cloud_restore_choice(&session.report) };
                    if let Some(ticket) = f.app.client.try_resolve_cloud_choice_scoped(
                        session.owner, session.login_epoch, session.origin, &session.report,
                        session.install_dir.clone(), choice, session.held_launch.clone(),
                    ) {
                        session.begin_resolving(action);
                        session.watch = Some(ChoiceWatch::new(ticket));
                    } else {
                        session.begin_resolving(action);
                        session.resolving.as_mut().unwrap().error = Some(t!("The request could not be sent. Recheck the saves before submitting again.").into());
                        session.reset_controls(frame);
                    }
                }
            }
            ConflictAction::PlayWithoutSyncing => {
                if let Some(session)=bp.cloud_conflict.session.as_mut(){
                    if let Some(scope)=session.origin
                        &&let Some(ticket)=f.app.client.try_play_without_cloud_scoped(session.owner,
                            session.login_epoch,scope,&session.report,session.install_dir.clone()){
                        session.begin_resolving(ConflictAction::PlayWithoutSyncing);
                        session.watch=Some(ChoiceWatch::new_bypass(ticket));
                    }else{
                        // Channel admission alone is not a launch receipt, and
                        // failure to send does not consume this original review.
                        session.begin_resolving(ConflictAction::PlayWithoutSyncing);
                        session.resolving.as_mut().unwrap().error=Some(t!("The request could not be sent. Recheck the saves before submitting again.").into());
                        session.reset_controls(frame);
                    }
                }
            }
        }
        if let Some(session) = bp.cloud_conflict.session.as_ref() {
            if let Some(scope) = session.origin {
                let watch = session.watch.clone();
                let cancel_wait = session.hold_cancel;
                let rejected = session.hold_cancel_rejected;
                screens::with_library(f.app, f.actions, |lib, _|
                    lib.remember_scoped_cloud_work(scope, &session.report, watch, cancel_wait, rejected));
            }
        }
        ui.ctx().request_repaint();
    }
}


fn reviewed_cloud_time(conflict: &model::CloudConflict, listed: &model::CloudFile) -> u64 {
    // Timestamp granularity is one second: a different-sized object can
    // carry the same time but cannot testify to the version under review.
    // Keep timestamp and byte readback on the same version boundary.
    if conflict.cloud_time == listed.time && conflict.cloud_size == listed.size {
        listed.time
    } else {
        0
    }
}

fn missing_cloud_label(c: &model::CloudConflict) -> &'static str {
    if has_cloud_metadata(c) { t!("Not measured") } else { t!("No cloud copy") }
}

#[cfg(test)]
fn review_cloud_file_label(c: &model::CloudConflict, remote: Option<&model::CloudFile>) -> String {
    let Some(remote) = remote else { return missing_cloud_label(c).to_owned(); };
    let size = if remote.size == c.cloud_size && remote.time == c.cloud_time {
        remote.size_for_display()
    } else {
        None
    };
    format!("{} \u{00b7} {}", timestamp_label(reviewed_cloud_time(c, remote)), review_size_label(size))
}

fn review_file_version_labels(
    c: &model::CloudConflict,
    remote: Option<&model::CloudFile>,
) -> (String, String) {
    let cloud_size = remote.and_then(|r| {
        if r.size == c.cloud_size && r.time == c.cloud_time {
            r.size_for_display()
        } else {
            None
        }
    });
    let (cloud_size_text, local_size_text) = distinct_size_labels(cloud_size, Some(c.local_size));
    let cloud = match remote {
        Some(r) => format!("{} \u{00b7} {}", timestamp_label(reviewed_cloud_time(c, r)), cloud_size_text),
        None => missing_cloud_label(c).to_owned(),
    };
    let local = format!("{} · {}", timestamp_label(c.local_time), local_size_text);
    (cloud, local)
}

fn stack_review_comparison(width: f32, gap: f32, text_s: f32) -> bool {
    // Keep approximately the same amount of text per line when text scales
    // independently of the viewport. Only the reading surface stacks; source
    // navigation and the Cancel/Continue bar keep their own rectangles.
    width < gap + 2.0 * 220.0 * text_s
}

fn reading_comparison_cards(
    width: f32, gap: f32, cloud_h: f32, local_h: f32, stacked: bool,
) -> (Rect, Rect) {
    let top = pos2(0.0, 0.0);
    if stacked {
        (
            Rect::from_min_size(top, vec2(width, cloud_h)),
            Rect::from_min_size(pos2(0.0, cloud_h + gap), vec2(width, local_h)),
        )
    } else {
        let size = vec2(width, cloud_h.max(local_h));
        (
            Rect::from_min_size(top, size),
            Rect::from_min_size(pos2(width + gap, 0.0), size),
        )
    }
}

pub(crate) fn equal_metadata_conflict_note(c: &model::CloudConflict,
    remote: Option<&model::CloudFile>,
) -> Option<&'static str> {
    (c.local_time != 0 && c.local_time == c.cloud_time && c.local_size == c.cloud_size
        && remote.is_some_and(|file| file.time == c.cloud_time
            // Legacy positive sizes remain displayable, but only a reported
            // raw size is proof of equality for this conflict's metadata.
            && file.reported_size() == Some(c.cloud_size)))
        .then(|| t!("Same timestamp and size, different contents."))
}

fn paint_conflict_file(ui: &mut Ui, c: &model::CloudConflict, remote: Option<&model::CloudFile>,
    changed: bool, s: f32, text: Color32, dim: Color32, accent: Color32) -> Rect {
    ui.vertical(|ui| {
        if changed {
            ui.add(egui::Label::new(egui::RichText::new(t!("Updated"))
                .font(w::font_semibold(14.5 * s)).color(accent)).wrap().selectable(false));
        }
        // The display-safe path owns the full width. The backend's raw
        // object key is never painted; the labelled version values wrap.
        let name: String = c.name.chars().map(|v| if v.is_control() { ' ' } else { v }).collect();
        ui.add(egui::Label::new(egui::RichText::new(name)
            .font(w::font(14.5 * s)).color(text)).wrap().selectable(false));
        if let Some(note) = equal_metadata_conflict_note(c, remote) {
            ui.add(egui::Label::new(egui::RichText::new(note)
                .font(w::font(14.5 * s)).color(accent)).wrap().selectable(false));
        }
        // The exact current remote row distinguishes known zero from
        // unavailable size; keep this signed readback inside C54's anchor
        // and disambiguate colliding rounded sizes when bytes differ.
        let (cloud, local) = review_file_version_labels(c, remote);
        let versions = [(t!("Cloud saves"), cloud), (t!("Local saves"), local)];
        let paint_version = |ui: &mut Ui, (label, value): (&str, String)| {
            ui.add(egui::Label::new(egui::RichText::new(label)
                .font(w::font_semibold(14.5 * s)).color(text)).wrap().selectable(false));
            ui.add(egui::Label::new(egui::RichText::new(value)
                .font(w::font(14.5 * s)).color(dim)).wrap().selectable(false));
        };
        if stack_review_comparison(ui.available_width(), ui.spacing().item_spacing.x, s) {
            for version in versions { paint_version(ui, version); }
        } else {
            ui.columns(2, |columns| {
                for (column, version) in columns.iter_mut().zip(versions) {
                    paint_version(column, version);
                }
            });
        }
    }).response.rect
}

// Use the same widgets, width, spacing, translations, and both versions as
// the actual row. This noninteractive child does not paint, scroll, or take
// an anchor from the real reading surface.
fn first_conflict_height(ui: &mut Ui, report: &CloudReport, reading: &ReviewReading,
    width: f32, text_s: f32) -> f32 {
    let Some(c) = report.conflicts.first() else { return 0.0 };
    let width = (width - ui.spacing().scroll.allocated_width()).max(1.0).floor();
    let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, f32::INFINITY));
    let mut measure = ui.new_child(egui::UiBuilder::new().id_salt("first-cloud-file-measure")
        .max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)).invisible());
    let remote = report.files.iter().rev().find(|file| file.name == c.name);
    paint_conflict_file(&mut measure, c, remote, reading.changed.contains(&c.name), text_s,
        Color32::PLACEHOLDER, Color32::PLACEHOLDER, Color32::PLACEHOLDER).height().ceil()
}

fn paint_conflict_content(ui: &mut Ui, report: &CloudReport, reading: &mut ReviewReading,
    s: f32, text: Color32, dim: Color32, accent: Color32) {
    let remote: BTreeMap<_, _> = report.files.iter().map(|f| (f.name.as_str(), f)).collect();
    let reveal = reading.reveal.take();
    let mut first_visible = None;
    for c in &report.conflicts {
        let row = paint_conflict_file(ui, c, remote.get(c.name.as_str()).copied(),
            reading.changed.contains(&c.name), s, text, dim, accent);
        if first_visible.is_none() && row.intersect(ui.clip_rect()).is_positive() {
            first_visible = Some(c.name.clone());
        }
        if reveal.as_deref() == Some(c.name.as_str()) {
            ui.scroll_to_rect(row, Some(egui::Align::Min));
        }
        ui.separator();
    }
    // No file is the anchor while the viewport is reading only metadata.
    reading.first_visible = first_visible;
}

fn cloud_review_width(view_width: f32, pad: f32, scale: f32) -> f32 {
    (view_width - 2.0 * pad).max(1.0).min(920.0 * scale)
}

struct MetaRow {
    label: Arc<egui::Galley>,
    value: Arc<egui::Galley>,
    stacked: bool,
}

impl MetaRow {
    fn height(&self, s: f32) -> f32 {
        let label = self.label.size().y;
        let value = self.value.size().y;
        let content = if self.stacked { label + value } else { label.max(value) };
        (content + 3.0 * s).max(24.0 * s)
    }
}

fn review_wrapped(p: &egui::Painter, value: &str, font: egui::FontId, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.append(value, 0.0, egui::TextFormat { font_id: font, color, ..Default::default() });
    job.wrap.max_width = (width - 1.0).max(1.0);
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

struct ReviewMetaCard {
    title: Arc<egui::Galley>,
    rows: Vec<MetaRow>,
    first_row_offset: f32,
    height: f32,
}

impl ReviewMetaCard {
    fn measure(p: &egui::Painter, t: &ui::Theme, s: f32, text_s: f32, width: f32,
        title: &str, values: &[(&str, String)]) -> Self {
        let title = review_wrapped(p, title, w::font_bold(18.0 * text_s), t.text, width - 56.0 * s);
        let rows = layout_meta_rows_scaled(p, t, s, text_s, width, values);
        let first_row_offset = (34.0 * s).max(title.size().y + 10.0 * s);
        let height = (28.0 * s + first_row_offset + rows.iter().map(|r| r.height(s)).sum::<f32>())
            .max(156.0 * s);
        Self { title, rows, first_row_offset, height }
    }

    fn paint(&self, p: &egui::Painter, t: &ui::Theme, s: f32, steam: bool, rect: Rect, icon: &str, accent: Color32) {
        paint_meta_card_measured(p, t, s, steam, rect, icon, &self.title, &self.rows, self.first_row_offset, accent);
    }
}

#[cfg(test)]
fn layout_meta_rows(p: &egui::Painter, t: &ui::Theme, s: f32, card_w: f32, rows: &[(&str, String)]) -> Vec<MetaRow> {
    layout_meta_rows_scaled(p, t, s, s, card_w, rows)
}

fn layout_meta_rows_scaled(p: &egui::Painter, t: &ui::Theme, s: f32, text_s: f32, card_w: f32, rows: &[(&str, String)]) -> Vec<MetaRow> {
    let width = (card_w - 28.0 * s).max(1.0);
    rows.iter().map(|(key, text)| {
        // Let long translated timestamps take a full, wrapping row rather
        // than ellipsizing either the value or its localized label.
        let label = review_wrapped(p, key, w::font(15.0 * text_s), t.text_dim, width);
        let value = review_wrapped(p, text, w::font_semibold(15.0 * text_s), t.text, width);
        let stacked = label.size().x + 8.0 * s + value.size().x > width;
        MetaRow { label, value, stacked }
    }).collect()
}

#[cfg(test)]
fn meta_card_height(s: f32, rows: &[MetaRow]) -> f32 {
    (62.0 * s + rows.iter().map(|r| r.height(s)).sum::<f32>()).max(156.0 * s)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_meta_card(
    p: &egui::Painter,
    t: &ui::Theme,
    s: f32,
    steam_skin: bool,
    rect: Rect,
    icon: &str,
    title: &str,
    rows: &[MetaRow],
    accent: Color32,
) {
    let title = review_wrapped(p, title, w::font_bold(18.0 * s), t.text, rect.width() - 56.0 * s);
    paint_meta_card_measured(p, t, s, steam_skin, rect, icon, &title, rows, 34.0 * s, accent);
}

#[allow(clippy::too_many_arguments)]
fn paint_meta_card_measured(
    p: &egui::Painter, t: &ui::Theme, s: f32, steam_skin: bool, rect: Rect,
    icon: &str, title: &Arc<egui::Galley>, rows: &[MetaRow], first_row_offset: f32, accent: Color32,
) {
    if steam_skin {
        zoo::paint_field_card(p, rect, false, s);
        p.rect_stroke(
            rect,
            paint::radius(zoo::CARD_RADIUS_CSS * s),
            Stroke::new(1.0, super::steam_skin::SpPalette::GREYNEUTRAL_8),
            StrokeKind::Inside,
        );
    } else {
        let r = paint::radius(12.0 * s);
        p.rect_filled(rect, r, t.surface);
        p.rect_stroke(
            rect,
            r,
            Stroke::new(1.0 * s, accent.gamma_multiply(0.45)),
            StrokeKind::Inside,
        );
    }
    let inner = rect.shrink(14.0 * s);
    p.text(
        pos2(inner.left(), inner.top() + 11.0 * s),
        Align2::LEFT_CENTER,
        icon,
        w::font(20.0 * s),
        accent,
    );
    p.galley(pos2(inner.left() + 28.0 * s, inner.top()), title.clone(), t.text);
    if steam_skin {
        let y = inner.top() + first_row_offset - 6.0 * s;
        p.line_segment(
            [pos2(inner.left(), y), pos2(inner.right(), y)],
            Stroke::new((1.0 * s).max(1.0), super::steam_skin::SpPalette::FIELD_SEPARATOR),
        );
    }
    let mut ry = inner.top() + first_row_offset;
    for row in rows {
        p.galley(pos2(inner.left(), ry), row.label.clone(), t.text_dim);
        let vy = if row.stacked { ry + row.label.size().y } else { ry };
        p.galley(pos2(inner.right() - row.value.size().x, vy), row.value.clone(), t.text);
        ry += row.height(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::{CloudConflict, CloudFile};

    #[test]
    fn w34_closed_manual_check_queue_requires_new_press_and_keeps_cancel() {
        use ConflictAction::{Cancel, CheckAgain, KeepLocalUpload};
        let mut session = ReviewSession::open(
            7, 440, PathBuf::from("fixture/A"), sample_report(true),
            None, DriveLocation::Internal, 10,
        );
        let old_report = session.report.clone();
        session.begin_resolving(KeepLocalUpload);
        session.resolving.as_mut().unwrap().error = Some("synthetic earlier failure".into());
        let check = ReviewControl::Action(CheckAgain);
        assert_eq!(session.click_control(check, 11), Some(CheckAgain));

        let now = std::time::Instant::now();
        // Inject the real API's closed-queue result without starting a client.
        session.record_manual_retry_enqueue(None, now, 11);
        assert!(session.manual_retry_unsent && session.manual_retry.is_none());
        let prior = session.resolving.as_ref().unwrap();
        assert_eq!(prior.action, KeepLocalUpload);
        assert_eq!(prior.error.as_deref(), Some("synthetic earlier failure"));
        assert!(session.same_receipt(7, 440, &old_report) && session.selected_source().is_none());
        assert_eq!(session.actions(), [Cancel, CheckAgain]);
        assert_eq!(session.focused, Cancel);
        assert_eq!(session.click_control(check, 11), None, "no replay on the rejected frame");
        assert_eq!(session.choose_presented_frame_press(
            &[(Press::A, true)], 12, true, None, || {},
        ), None, "held A cannot retry");
        assert_eq!(session.handle_press(Press::B, 12), Some(Cancel));
        assert_eq!(session.click_control(check, 13), Some(CheckAgain));
        session.record_manual_retry_enqueue(Some(102), now, 13);
        assert!(!session.manual_retry_unsent);
        assert_eq!(session.manual_retry, Some((102, now)));
        assert_eq!(session.resolving.as_ref().unwrap().action, CheckAgain);
        assert_eq!(session.actions(), [Cancel], "one read pending, no implicit choice");
    }

    #[test]
    fn w52_cloud_scoped_read_wait_and_timeout_do_not_claim_a_new_choice() {
        use ConflictAction::{Cancel, CheckAgain, KeepLocalUpload};
        let now = std::time::Instant::now();
        let mut session = ReviewSession::open(
            7, 440, PathBuf::from("fixture/copy"), sample_report(true),
            None, DriveLocation::Internal, 10,
        );
        session.begin_resolving(KeepLocalUpload);

        session.record_manual_retry_enqueue(None, now, 11);
        let unsent = t!("The request could not be sent. Recheck the saves before submitting again.");
        assert_eq!(session.recheck_notice(now), Some((unsent, true)));

        session.record_manual_retry_enqueue(Some(101), now, 12);
        let checking = t!("Checking pending cloud saves…");
        assert_eq!(session.recheck_notice(now), Some((checking, false)));
        assert_eq!(session.actions(), [Cancel]);
        assert_eq!(
            session.recheck_notice(now + std::time::Duration::from_secs(15)),
            Some((t!("Waiting for Steam to report the result. Do not submit again."), false)),
        );

        session.finish_manual_recheck_unconfirmed(13, false);
        assert_eq!(session.recheck_notice(now), None);
        assert_eq!(session.resolving.as_ref().and_then(|res| res.error.as_deref()),
            Some(issue_reason(client::cloud::CloudIssue::Timeout)));
        assert_eq!(session.actions(), [Cancel, CheckAgain]);
        assert_eq!(session.click_control(ReviewControl::Action(CheckAgain), 13), None);
        assert_eq!(session.handle_press(Press::B, 14), Some(Cancel));
        assert!(session.selected_source().is_none());

        session.record_manual_retry_enqueue(Some(102), now, 15);
        session.finish_manual_recheck_unconfirmed(16, true);
        assert_eq!(session.resolving.as_ref().and_then(|res| res.error.as_deref()),
            Some(recheck_unconfirmed_note()));
        assert_ne!(session.resolving.as_ref().and_then(|res| res.error.as_deref()), Some(unsent));
    }

    // ARM64 copy capture requires discovery of a real registered volume.
    // This scope test uses only two private, empty directories off that target.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w34_manual_check_rejects_late_request_and_wrong_or_removed_copy() {
        use client::{CloudReportSource, Event};
        let tmp = tempfile::tempdir().unwrap();
        let a_dir = tmp.path().join("copy-a");
        let b_dir = tmp.path().join("copy-b");
        std::fs::create_dir(&a_dir).unwrap();
        std::fs::create_dir(&b_dir).unwrap();
        let a = CloudReportSource::capture(7, 9, 440, &a_dir).unwrap();
        let b = CloudReportSource::capture(7, 9, 440, &b_dir).unwrap();
        let mut report = sample_report(true);
        report.bind_restore_space(model::RestoreSpace::Measured { required: 128, available: 128 });
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        let publish = |state: &mut client::State, source: &CloudReportSource, read, request| {
            state.apply(&Event::CloudSyncing { app_id: 440 });
            state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 9, app_id: 440, read });
            state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
            state.apply(&Event::CloudSourceRead {
                source: source.clone(), read, request: Some(request), report: report.clone(),
            });
        };
        publish(&mut state, &a, 1, 100);
        assert!(current_manual_retry_report(&state, &a, 101).is_none(), "old request");
        publish(&mut state, &b, 2, 101);
        assert!(current_manual_retry_report(&state, &a, 101).is_none(), "same AppID, other copy");
        publish(&mut state, &a, 3, 101);
        assert_eq!(current_manual_retry_report(&state, &a, 101).map(|(read, r)| (read, r.restore_space())),
            Some((3, Some(model::RestoreSpace::Measured { required: 128, available: 128 }))));
        state.steam_id = 8;
        assert!(current_manual_retry_report(&state, &a, 101).is_none(), "other account cannot consume same AppID/read");
        state.steam_id = 7;
        // Remove the originally checked mount path from the fixture namespace,
        // retaining its directory as a stand-in for a disconnected volume.
        std::fs::rename(&a_dir, tmp.path().join("detached-copy")).unwrap();
        assert_eq!(state.cloud_read_for_request(&a, 101), Some(3), "actor read is still cached");
        assert!(current_manual_retry_report(&state, &a, 101).is_none(), "source was removed");
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w45_held_refresh_accepts_only_exact_new_copy_turn_request() {
        let tmp = tempfile::tempdir().unwrap();
        let a_dir = tmp.path().join("a");
        let b_dir = tmp.path().join("b");
        std::fs::create_dir(&a_dir).unwrap();
        std::fs::create_dir(&b_dir).unwrap();
        let a = client::CloudReportSource::capture(7, 9, 440, &a_dir).unwrap();
        let b = client::CloudReportSource::capture(7, 9, 440, &b_dir).unwrap();
        let scope = client::LaunchScope { owner: 7, login_epoch: 9, app_id: 440,
            turn: 5, phase: client::LaunchPhase::Cloud };
        let mut old = sample_report(true);
        old.bind_restore_space(model::RestoreSpace::Unknown);
        let mut fresh = old.clone();
        fresh.review = Some(Arc::new(()));
        fresh.bind_restore_space(model::RestoreSpace::Measured { required: 128, available: 127 });
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn{steam_id:7, account:"fixture".into()});
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:9});
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchScoped { scope, outcome: client::LaunchOutcome::Begun });
        state.apply(&client::Event::LaunchScoped { scope, outcome: client::LaunchOutcome::HeldCloudReview });
        let publish = |state: &mut client::State, source: &client::CloudReportSource, read, request| {
            use client::Event;
            state.apply(&Event::CloudSyncing { app_id: 440 });
            state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 9, app_id: 440, read });
            state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 9, app_id: 440,
                report: fresh.review.clone().unwrap(), origin: Some(scope) });
            state.apply(&Event::CloudReport { report: fresh.clone(), held_launch: None });
            state.apply(&Event::CloudQuotaReadFinished { owner: 7, epoch: 9, app_id: 440, read, limit: None });
            state.apply(&Event::CloudSourceRead { source: source.clone(), read, request: Some(request), report: fresh.clone() });
        };
        let mut retry = HeldRefresh { source: a.clone(), request: 101, scope,
            began: std::time::Instant::now(), outcome: None };
        let mut waiting = ReviewSession::open(7, 440, a_dir.clone(), old.clone(),
            Some(client::LaunchArgs::user(String::new())), DriveLocation::Internal, 10);
        waiting.login_epoch = 9;
        waiting.origin = Some(scope);
        assert_eq!(waiting.click_control(ReviewControl::Action(ConflictAction::CheckAgain), 11),
            Some(ConflictAction::CheckAgain));
        waiting.record_held_retry(Some(retry.clone()), 11);
        assert_eq!(waiting.actions(), [ConflictAction::Cancel]);
        assert_eq!(waiting.click_control(ReviewControl::Action(ConflictAction::CheckAgain), 12), None);
        publish(&mut state, &a, 1, 100);
        assert!(retry.replacement(&state, &old, scope).is_none(), "old request");
        publish(&mut state, &b, 2, 101);
        assert!(retry.replacement(&state, &old, scope).is_none(), "other copy");
        publish(&mut state, &a, 3, 101);
        let exact = retry.replacement(&state, &old, scope).expect("fresh exact conflict");
        assert_eq!(exact.restore_space(), Some(model::RestoreSpace::Measured { required: 128, available: 127 }));
        waiting.replace_choice_report(Some(scope), exact.clone(), 13);
        assert_eq!(waiting.focused_control(), ReviewControl::Action(ConflictAction::Cancel));
        assert!(!waiting.can_apply(ConflictAction::UseCloudWithBackup));
        let other = client::LaunchScope { turn: 6, ..scope };
        assert!(retry.replacement(&state, &old, other).is_none(), "wrong turn");
        state.apply(&client::Event::CloudSourceReadRejected { source: b, request: 100, busy: false });
        assert!(!retry.observe_outcome(&state,&old), "old request and wrong copy");
        state.apply(&client::Event::CloudSourceReadRejected { source: a.clone(), request: 101, busy: false });
        assert!(!retry.observe_outcome(&state,&old), "generic receipt is not a held terminal");
        let token=fresh.review.clone().unwrap();
        let mut check=HeldRefresh{source:a.clone(),request:102,scope,began:std::time::Instant::now(),outcome:None};
        state.apply(&client::Event::HeldCloudCheckReceipt{source:a,scope,review:token,request:102,
            outcome:client::HeldCloudCheckOutcome::NoConflict});
        assert!(check.observe_outcome(&state,&fresh));
        assert!(check.clean());
        let mut session=ReviewSession::open(7,440,a_dir,fresh,Some(client::LaunchArgs::user(String::new())),DriveLocation::Internal,11);
        session.login_epoch=9;session.origin=Some(scope);session.held_retry=Some(check);
        assert_eq!(session.actions(),[ConflictAction::Cancel]);
        assert!(!session.can_apply(ConflictAction::KeepLocalUpload));
        assert!(!session.can_apply(ConflictAction::PlayWithoutSyncing));
        assert_eq!(session.held_cancel_scope(&state),Some(scope));
    }

    #[test]
    fn w52_held_family_block_retires_staged_source_and_requires_new_press() {
        use crate::builtin::library::FamilyLaunchBlock::*;
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal=inert_launch_review();
        let s=modal.session.as_mut().unwrap();
        s.login_epoch=9;
        s.origin=Some(client::LaunchScope {owner:s.owner,login_epoch:9,app_id:s.app_id,turn:4,phase:client::LaunchPhase::Cloud});
        for block in [AllCopiesInUse,PreferredLenderBusy] {
            let reason = match block {
                AllCopiesInUse => t!("All family copies in use"),
                PreferredLenderBusy => t!("Preferred copy in use"),
            };
            s.pending_source=Some(KeepLocalUpload);
            s.set_focus(Continue);
            s.observe_family_block(Some(block),Some(reason),11);
            assert_eq!(s.focused_control(),Action(Cancel));
            assert!(s.pending_source.is_none());
            assert_eq!(s.actions(),[Cancel,CheckAgain]);
            assert!(!s.control_enabled(Action(KeepLocalUpload)) && !s.control_enabled(Action(UseCloudWithBackup)));
            assert!(!s.control_enabled(Continue) && !s.can_apply(PlayWithoutSyncing));
            assert!(s.control_enabled(Action(Cancel)));
            s.observe_family_block(None,None,12);
            assert!(!s.armed(12));
            assert!(s.pending_source.is_none());
            assert!(s.armed(13) && s.can_apply(KeepLocalUpload));
        }
    }

    #[test]
    fn w53_m29p_family_block_distinguishes_own_copy_and_expired_report() {
        use crate::builtin::library::FamilyLaunchBlock::*;
        use ConflictAction::*;
        use ReviewControl::*;
        use model::{Family, FamilyMember, FamilyPlayingMember, FamilyRole, FamilyRunningApp, FamilyStatus, SharedApp};

        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&client::Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        state.apply(&client::Event::Family {
            steam_id: 7,
            result: Ok(FamilyStatus {
                role: FamilyRole::Adult,
                family: Some(Family {
                    id: 42,
                    shared_available: true,
                    members: [7, 8, 9, 10]
                        .into_iter()
                        .map(|steam_id| FamilyMember {
                            steam_id,
                            role: FamilyRole::Adult,
                            ..Default::default()
                        })
                        .collect(),
                    shared: vec![
                        SharedApp { app_id: 201, owners: vec![8, 9], ..Default::default() },
                        SharedApp { app_id: 202, owners: vec![7, 8], ..Default::default() },
                    ],
                    preferred: vec![(201, 8), (202, 8)],
                    ..Default::default()
                }),
                ..Default::default()
            }),
        });
        let report_running = |state: &mut client::State, app_id: AppId, playing: &[(SteamId, SteamId)]| {
            state.apply(&client::Event::FamilyRunningApps {
                steam_id: 7,
                family_id: 42,
                apps: vec![FamilyRunningApp {
                    app_id,
                    playing_members: playing
                        .iter()
                        .map(|&(member, owner)| FamilyPlayingMember { member, owner })
                        .collect(),
                }],
            });
        };

        // (1) Directly owned multi-copy game where viewer's own copy is occupied
        // while another family copy is free: must say "Your copy is in use",
        // never "Preferred copy in use".
        let scope_own = client::LaunchScope {
            owner: 7,
            login_epoch: 9,
            app_id: 202,
            turn: 4,
            phase: client::LaunchPhase::Cloud,
        };
        state.apply(&client::Event::LaunchScoped { scope: scope_own, outcome: client::LaunchOutcome::Begun });
        state.apply(&client::Event::LaunchScoped { scope: scope_own, outcome: client::LaunchOutcome::HeldCloudReview });
        report_running(&mut state, 202, &[(10, 7)]);

        let mut own_report = sample_report(true);
        own_report.app_id = 202;
        let mut s = ReviewSession::open(
            7,
            202,
            PathBuf::from("w53-own-copy"),
            own_report,
            Some(client::LaunchArgs::user(String::new())),
            DriveLocation::Internal,
            10,
        );
        s.login_epoch = 9;
        s.origin = Some(scope_own);
        s.pending_source = Some(KeepLocalUpload);
        s.set_focus(Continue);
        let rev0 = s.source_revision;
        assert_eq!(s.observe_family_state(&state, 11), Some(PreferredLenderBusy));
        assert_eq!(s.family_block_note(), Some(t!("Your copy is in use")));
        assert_ne!(s.family_block_note(), Some(t!("Preferred copy in use")));
        assert!(s.pending_source.is_none());
        assert_eq!(s.focused_control(), Action(Cancel));
        assert_ne!(s.source_revision, rev0);
        assert!(!s.armed(11));
        assert_eq!(s.actions(), [Cancel, CheckAgain]);

        // While family_block is active with a fresh report, request_family_display_repaint
        // schedules a finite repaint so expiry can refresh the projected notice.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let input = |time| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
            time: Some(time),
            focused: true,
            ..Default::default()
        };
        // egui 0.37 arms a zero-delay repaint at startup. A quiet negative
        // control distinguishes the family's actual deadline from that repaint.
        let idle = (0..8).any(|frame| {
            let mut warm = ctx.run_ui(input(f64::from(frame) / 60.0), |_| {});
            textures.finish(&mut warm);
            warm.viewport_output[&egui::ViewportId::ROOT].repaint_delay == std::time::Duration::MAX
        });
        assert!(idle, "empty viewport must settle before checking the family deadline");
        let mut out = ctx.run_ui(
            input(1.0),
            |ui| {
                super::super::identity::request_family_display_repaint(ui.ctx(), &state, s.app_id);
            },
        );
        textures.finish(&mut out);
        let repaint_delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(repaint_delay > std::time::Duration::ZERO);
        assert!(repaint_delay <= std::time::Duration::from_secs(120));

        // Steady-state re-observation with unchanged block & reason preserves focus/revision.
        s.set_focus(Action(CheckAgain));
        let rev1 = s.source_revision;
        let card = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 500.0));
        let id_before = s.presentation_identity(0, 7, 9, card, 1.0, true);
        assert_eq!(s.observe_family_state(&state, 12), Some(PreferredLenderBusy));
        assert_eq!(s.source_revision, rev1);
        assert_eq!(s.focused_control(), Action(CheckAgain));

        // (2) When the display lifetime expires, the negative gate stays active while
        // the projected reason shifts to "Copy availability unknown"; this must retire
        // staged controls, bump source_revision, and update presentation_identity.
        assert_eq!(PreferredLenderBusy.final_launch_reason(&state, 999), t!("Copy availability unknown"));
        s.observe_family_block(Some(PreferredLenderBusy), Some(t!("Copy availability unknown")), 13);
        assert_eq!(s.family_block_note(), Some(t!("Copy availability unknown")));
        assert_eq!(s.focused_control(), Action(Cancel));
        assert!(s.pending_source.is_none());
        assert_ne!(s.source_revision, rev1);
        assert!(!s.armed(13));
        assert_eq!(s.actions(), [Cancel, CheckAgain]);
        assert_ne!(s.presentation_identity(0, 7, 9, card, 1.0, true), id_before);

        // (3) Borrowed explicit preferred copy vs all copies in use vs release.
        let scope_borrowed = client::LaunchScope {
            owner: 7,
            login_epoch: 9,
            app_id: 201,
            turn: 5,
            phase: client::LaunchPhase::Cloud,
        };
        state.apply(&client::Event::LaunchScoped { scope: scope_borrowed, outcome: client::LaunchOutcome::Begun });
        state.apply(&client::Event::LaunchScoped { scope: scope_borrowed, outcome: client::LaunchOutcome::HeldCloudReview });
        report_running(&mut state, 201, &[(10, 8)]);
        let mut borrowed_report = sample_report(true);
        borrowed_report.app_id = 201;
        let mut borrowed = ReviewSession::open(
            7,
            201,
            PathBuf::from("w53-borrowed-copy"),
            borrowed_report,
            Some(client::LaunchArgs::user(String::new())),
            DriveLocation::Internal,
            10,
        );
        borrowed.login_epoch = 9;
        borrowed.origin = Some(scope_borrowed);
        assert_eq!(borrowed.observe_family_state(&state, 11), Some(PreferredLenderBusy));
        assert_eq!(borrowed.family_block_note(), Some(t!("Preferred copy in use")));
        report_running(&mut state, 201, &[(10, 8), (9, 9)]);
        assert_eq!(borrowed.observe_family_state(&state, 12), Some(AllCopiesInUse));
        assert_eq!(borrowed.family_block_note(), Some(t!("All family copies in use")));
        report_running(&mut state, 201, &[(9, 9)]);
        assert_eq!(borrowed.observe_family_state(&state, 13), None);
        assert_eq!(borrowed.family_block_note(), None);
        assert!(!borrowed.armed(13));
        assert!(borrowed.armed(14) && borrowed.can_apply(KeepLocalUpload));
    }

    #[test]
    fn w52_held_review_size_presence_changes_highlight_without_raw_content_claim() {
        let mut old=sample_report(true);
        let name=old.files[0].name.clone();
        old.files[0].size=0;
        old.files[0].size_reported=false;
        let mut known=old.clone();known.files[0].size_reported=true;
        let mut reading=ReviewReading::default();
        reading.replace_rows(&old,&known);
        assert!(reading.changed.contains(&name));
        reading.replace_rows(&known,&old);
        assert!(reading.changed.contains(&name));
        reading.replace_rows(&known,&known);
        assert!(!reading.changed.contains(&name));
    }

    #[test]
    fn w29_cloud_entrance_fences_positive_input_but_cancel_is_immediate() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        session.set_focus(Action(KeepLocalUpload));
        let src = [Action(KeepLocalUpload)];
        assert_eq!(session.choose_presented_frame_press(&[(Press::A, false)], 11, false, Some(&src), || {}), None);
        assert!(session.selected_source().is_none());
        assert_eq!(session.choose_presented_frame_press(&[(Press::A, true)], 12, true, Some(&src), || {}), None);
        assert!(session.selected_source().is_none(), "repeat of opening key cannot stage");
        assert_eq!(session.choose_presented_frame_press(&[(Press::A, false)], 13, true, Some(&[]), || {}), None);
        assert!(session.selected_source().is_none(), "clipped target must not stage");
        assert_eq!(session.choose_presented_frame_press(&[(Press::A, false)], 14, true, Some(&src), || {}), None);
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));
        let controls = [Action(KeepLocalUpload), Continue];
        assert_eq!(session.choose_presented_frame_press(&[(Press::Move(Dir::Down), false), (Press::A, false)], 15, true, Some(&controls), || {}), None);
        assert_eq!(session.focused_control(), Continue);
        assert_eq!(session.choose_presented_frame_press(&[(Press::A, true)], 16, true, Some(&controls), || {}), None);
        assert_eq!(session.choose_presented_frame_press(&[(Press::A, false)], 17, true, Some(&controls), || {}), Some(KeepLocalUpload));

        let mut another = inert_launch_review();
        let s = another.session.as_mut().unwrap();
        assert_eq!(s.choose_presented_frame_press(&[(Press::A,false),(Press::B,false)], 10, false, Some(&[]), || {}), None);
        assert_eq!(s.choose_presented_frame_press(&[(Press::A,false),(Press::B,true)], 11, false, Some(&[]), || {}), None);
        assert_eq!(s.choose_presented_frame_press(&[(Press::B,false)], 12, false, Some(&[]), || {}), Some(Cancel));
        assert!(s.selected_source().is_none());
    }

    #[test]
    fn w29_cloud_presentation_identity_retires_epoch_receipt_visit_and_bounds() {
        let mut modal = inert_launch_review();
        let s = modal.session.as_mut().unwrap();
        let card = Rect::from_min_size(pos2(100.0,100.0),vec2(500.0,240.0));
        let first = s.presentation_identity(4, s.owner, s.login_epoch, card, 1.0, true);
        assert_ne!(first, s.presentation_identity(5, s.owner, s.login_epoch, card, 1.0, true));
        assert_ne!(first, s.presentation_identity(4, s.owner, s.login_epoch + 1, card, 1.0, true));
        assert_ne!(first, s.presentation_identity(4, s.owner, s.login_epoch, card.translate(vec2(2.0,0.0)), 1.0, true));
        assert_ne!(first, s.presentation_identity(4, s.owner, s.login_epoch, card, 1.0, false));
        let mut reopened = ReviewSession::open(s.owner, s.app_id, s.install_dir.clone(),
            s.report.clone(), s.held_launch.clone(), s.drive, s.opened_frame);
        reopened.login_epoch = s.login_epoch;
        reopened.origin = s.origin;
        reopened.manual_copy = s.manual_copy.clone();
        assert_ne!(first, reopened.presentation_identity(4, reopened.owner, reopened.login_epoch, card, 1.0, true),
            "reopening the exact same report in the same frame still requires fresh presentation");
        let prior_origin = s.origin;
        s.origin = Some(client::LaunchScope { owner:s.owner, login_epoch:7, app_id:s.app_id,
            turn:9, phase:client::LaunchPhase::Cloud });
        assert_ne!(first, s.presentation_identity(4, s.owner, s.login_epoch, card, 1.0, true));
        s.origin = prior_origin;
        s.report.review = Some(Arc::new(()));
        assert_ne!(first, s.presentation_identity(4, s.owner, s.login_epoch, card, 1.0, true));
        assert!(review_fully_visible(card, card));
        assert!(!review_fully_visible(card, card.shrink(1.0)));
    }

    #[test]
    fn w52_cloud_footer_complete_text_and_hit_rect_share_wrapped_rows() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 720.0));
        for scale in [1.0, 1.25, 1.5] {
            let mut witnessed = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let labels = [
                    (ReviewControl::Action(ConflictAction::Cancel), "Cancel"),
                    (ReviewControl::Continue, "Continue reviewing the selected local copy before replacing any cloud files"),
                    (ReviewControl::Action(ConflictAction::CheckAgain), "Wait for the current synchronization check to be confirmed"),
                ];
                let (buttons, height) = measure_review_footer(ui, &labels, 285.0, scale, scale, true);
                assert_eq!(buttons.len(), labels.len());
                assert!(buttons[1].local.height() > (zoo::BUTTON_HEIGHT_CSS * scale).max(44.0));
                for (i, button) in buttons.iter().enumerate() {
                    let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(285.0, height));
                    assert!(button.label_complete && review_fully_visible(button.local, clip));
                    for prior in &buttons[..i] {
                        assert!(!prior.local.intersect(button.local).is_positive());
                    }
                    let galley = button.steam_label.clone().unwrap();
                    assert_eq!(galley.text(), format!("{}  {}", button.control.icon(), labels[i].1));
                    let ink = review_footer_ink(&galley);
                    let offset = button.local.center() - ink.center().to_vec2();
                    assert!(review_fully_visible(ink.translate(offset.to_vec2()), button.local));
                    paint_review_footer_button(ui.painter(), button.local, galley, zoo::ZooButtonState::Idle, scale);
                }
                let (cancel, cancel_height, restricted) =
                    fit_review_footer(ui, &labels, 285.0, scale, scale, true, 80.0, 80.0);
                assert!(restricted);
                assert_eq!(cancel.len(), 1);
                assert_eq!(cancel[0].control, ReviewControl::Action(ConflictAction::Cancel));
                assert!(cancel[0].label_complete && cancel_height <= 80.0);
                let (empty, height, restricted) =
                    fit_review_footer(ui, &labels, 285.0, scale, scale, true, 1.0, 1.0);
                assert!(restricted && empty.is_empty() && height == 0.0);
                witnessed = true;
            });
            textures.finish(&mut out);
            assert!(witnessed);
        }
    }

    #[test]
    fn w29_cloud_d01_entire_content_uses_completed_shown_card_and_fake_clock() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,false);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,220.0));
        let color=Color32::from_rgb(120,80,40);
        let identity=Id::new("synthetic-cloud-entrance");
        let mut run=|time| {
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen),time:Some(time),focused:true,..Default::default() }, |ui| {
                let (shown,_,guard)=zoo::paint_d01_entrance_gated(ui,screen,card,1.0,true,identity,true,1.0);
                let target=Rect::from_center_size(shown.center(),vec2(140.0,44.0));
                assert!(review_fully_visible(target, shown.intersect(screen)));
                ui.painter().rect_filled(target,0.0,color);
                result=Some((shown,target,guard.confirmation_allowed()));
            });
            textures.finish(&mut out);
            let (shown,target,ready)=result.unwrap();
            let alpha=out.shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(r) if r.rect==target => Some(r.fill.a()),
                _=>None,
            }).unwrap_or(0); // At zero alpha the production helper replaces the body shape with Noop.
            (shown,ready,alpha)
        };
        let first=run(1.0);
        assert!(!first.1);
        if first.0 != card {
            assert!(first.0.top()>card.top() && first.2==0);
            let mid=run(1.25);
            assert!(mid.0.top()<first.0.top() && !mid.1 && mid.2>0 && mid.2<255);
            let settled=run(1.5);
            assert_eq!(settled.0,card);
            assert!(!settled.1 && settled.2==255,"settled geometry needs completed presentation first");
            assert!(run(1.516).1);
        } else {
            // Eco/low-power uses the same genuine completed-frame gate.
            run(1.016);
            assert!(run(1.032).1);
        }
    }

    #[test]
    fn w29_cloud_reduced_motion_drains_opening_release_and_fences_new_identity() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,220.0));
        let point=card.center();
        let event=|pressed| egui::Event::PointerButton {pos:point,button:egui::PointerButton::Primary,
            pressed,modifiers:egui::Modifiers::NONE};
        let identity=Id::new("synthetic-cloud-old");
        let mut run=|time, active, id: Id, events| {
            let mut result=(false,false);
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(time),
                focused:true,events,..Default::default()}, |ui| {
                let (shown,_,guard)=zoo::paint_d01_entrance_gated(ui,screen,card,1.0,active,id,true,1.0);
                assert_eq!(shown,card);
                let target=Rect::from_center_size(shown.center(),vec2(140.0,44.0));
                let ready=guard.confirmation_allowed() && review_fully_visible(target,shown.intersect(screen));
                let click=ready && ui.interact(target,id.with("affirmative"),Sense::click()).clicked();
                result=(ready,click);
            });
            textures.finish(&mut out); result
        };
        assert_eq!(run(1.0,true,identity,vec![egui::Event::PointerMoved(point),event(true)]),(false,false));
        assert!(!run(1.016,true,identity,vec![]).1);
        assert!(!run(1.032,true,identity,vec![event(false)]).1);
        run(1.048,true,identity,vec![]);
        assert!(!run(1.064,true,identity,vec![event(true)]).1);
        assert!(run(1.080,true,identity,vec![event(false)]).1);
        assert!(!run(1.096,false,identity,vec![]).0);
        let replacement=Id::new("synthetic-cloud-replacement");
        assert!(!run(1.112,true,replacement,vec![]).0);
        assert!(run(1.128,true,replacement,vec![]).0);
    }

    #[test]
    fn w29_cloud_discarded_entrance_presentation_does_not_arm() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes=std::num::NonZeroUsize::new(2).unwrap());
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,220.0));
        let id=Id::new("synthetic-cloud-discard");
        let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(1.0),focused:true,..Default::default()}, |ui| {
            if ui.ctx().current_pass_index()==0 {
                let (_,_,guard)=zoo::paint_d01_entrance_gated(ui,screen,card,1.0,true,id,true,1.0);
                assert!(!guard.confirmation_allowed());
                ui.ctx().request_discard("synthetic cloud frame invalidated");
            }
        });
        textures.finish(&mut out);
        let mut ready=true;
        let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(1.016),focused:true,..Default::default()}, |ui| {
            let (_,_,guard)=zoo::paint_d01_entrance_gated(ui,screen,card,1.0,true,id,true,1.0);
            ready=guard.confirmation_allowed();
        });
        textures.finish(&mut out);
        assert!(!ready, "discarded pass cannot credit complete presentation");
    }

    #[test]
    fn review_file_viewport_can_scroll_past_preview_without_truncating_rows() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut report = CloudReport { app_id: 440, ..Default::default() };
        for i in 0..12 {
            let name = format!("subfolder/long-save-slot-{i:02}.sav");
            report.conflicts.push(model::CloudConflict { name, local_time: 1716400000 + i,
                cloud_time: 0, local_size: 17, cloud_size: 0 });
        }
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 115.0));
        let mut first_y = None;
        let mut moved = false;
        let mut reading = ReviewReading::default();
        for frame in 0..40 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(area), time: Some(frame as f64 / 60.0),
                ..Default::default() }, |ui| review_scroller(ui, area, Id::new("w46-scroll"),
                    if frame > 0 { 2 } else { 0 }, 0, 1.0, |ui| paint_conflict_content(ui, &report,
                        &mut reading, 1.0, Color32::WHITE, Color32::GRAY, Color32::BLUE)));
            textures.finish(&mut out);
            for shape in &out.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    if t.galley.job.text.starts_with("subfolder/") {
                        assert!(!t.galley.elided);
                        if t.galley.job.text.ends_with("00.sav") {
                            let start = *first_y.get_or_insert(t.pos.y);
                            moved |= t.pos.y < start - 1.0;
                        } else if t.galley.job.text.ends_with("11.sav") && t.pos.y < area.bottom() {
                            moved = true;
                        }
                    }
                }
            }
        }
        assert!(first_y.is_some() && moved, "controller must scroll the file viewport, not the buttons");
    }

    #[test]
    fn w44_conflict_rows_keep_wrapped_path_and_known_version_sides() {
        let name = format!("fixture/{}/slot.sav", "a-very-long-synthetic-folder/".repeat(8));
        let mut report = sample_report(true);
        report.conflicts.truncate(1);
        report.files.truncate(1);
        let c = &mut report.conflicts[0];
        c.name = name.clone();
        c.local_time = 0;
        c.local_size = 0;
        c.cloud_time = 0;
        c.cloud_size = 0;
        report.files[0].name = name.clone();
        report.files[0].time = 0;
        report.files[0].size = 0;
        report.files[0].size_reported = false; // Unknown, not an explicit zero-byte copy.

        let local_value = format!("{} · {}", timestamp_label(0), ui::bytes(0));
        let cloud_value = format!("{} · {}", timestamp_label(0), review_size_label(None));
        assert_ne!(cloud_value, local_value, "unknown cloud size is not a zero-byte local file");

        for (s, width, height, expect_stacked) in [1.0_f32, 1.42, 1.5].into_iter()
            .flat_map(|s| [(s, 390.0, 720.0, true), (s, 720.0, 460.0, false), (s, 820.0, 720.0, false)]) {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
            for have_cloud in [true, false] {
                let mut row = report.clone();
                if !have_cloud {
                    row.files.clear();
                }
                let mut stacked = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(area), ..Default::default() },
                    |ui| {
                        stacked = Some(stack_review_comparison(
                            ui.available_width(), ui.spacing().item_spacing.x, s));
                        paint_conflict_content(ui, &row, &mut ReviewReading::default(),
                            s, Color32::WHITE, Color32::GRAY, Color32::BLUE);
                    });
                textures.finish(&mut out);
                assert_eq!(stacked, Some(expect_stacked));
                let pos_for = |wanted: &str| {
                    out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text.as_str() == wanted => {
                            assert!(!t.galley.elided);
                            Some((t.pos, t.galley.rows.len(), t.galley.size()))
                        }
                        _ => None,
                    }).expect("full file path, version label or value")
                };
                let (path, rows, path_size) = pos_for(&name);
                let (cloud_label, _, cloud_label_size) = pos_for(t!("Cloud saves"));
                let (local_label, _, local_label_size) = pos_for(t!("Local saves"));
                let expected = if have_cloud { cloud_value.as_str() } else { t!("No cloud copy") };
                let (cloud, _, cloud_size) = pos_for(expected);
                let (local, _, local_size) = pos_for(&local_value);
                assert!(rows > 1 && path.y + path_size.y <= cloud_label.y + 1.0);
                assert!(cloud.y > cloud_label.y && local.y > local_label.y);
                if expect_stacked {
                    assert!((cloud_label.x - local_label.x).abs() <= 1.0
                        && (cloud.x - local.x).abs() <= 1.0);
                    assert!(cloud.y + cloud_size.y <= local_label.y + 1.0);
                } else {
                    assert!(path.y + path_size.y <= local_label.y + 1.0);
                    assert!(cloud_label.x < local_label.x && cloud.x < local.x);
                    assert!(cloud_label.x + cloud_label_size.x <= local_label.x + 1.0
                        && cloud.x + cloud_size.x <= local.x + 1.0);
                }
                for (pos, size) in [
                    (path, path_size),
                    (cloud_label, cloud_label_size),
                    (cloud, cloud_size),
                    (local_label, local_label_size),
                    (local, local_size),
                ] {
                    assert!(area.contains_rect(Rect::from_min_size(pos, size)));
                }
            }
        }
    }


    fn w46_compare_fixture() -> CloudReport {
        let mut report = CloudReport { app_id: 440, review: Some(Arc::new(())), ..Default::default() };
        for i in 0..12 {
            // The repeated synthetic directory already includes its separator.
            // A second '/' would make the fixture fail closed on an empty
            // component before exercising report replacement.
            let name = format!("fixture/{}保存-{i:02}.sav",
                "这是很长的合成用户路径-SyntheticUserWithLongDirectory/".repeat(3));
            let time = 1_716_400_000 + i;
            report.files.push(CloudFile { raw: format!("%WinMyDocuments%{name}"),
                name: name.clone(), time, size: 8192, size_reported: true });
            report.conflicts.push(CloudConflict { name, local_time: time + 60,
                local_size: 17, cloud_time: time, cloud_size: 8192 });
        }
        report
    }

    #[test]
    fn w46_cloud_new_receipt_reveals_changed_path_without_carrying_choice() {
        use ConflictAction::{Cancel, KeepLocalUpload};
        use ReviewControl::{Action, Continue};
        let old = w46_compare_fixture();
        assert!(report_ready(&old));
        // The previously malformed synthetic path must still be rejected:
        // a valid display path cannot authorize a malformed remote object,
        // nor can an exact remote/display pair authorize an empty component.
        let mut invalid_raw = old.clone();
        invalid_raw.files[0].raw = invalid_raw.files[0].raw.replacen("fixture/", "fixture//", 1);
        assert!(!report_ready(&invalid_raw));
        let mut invalid_pair = invalid_raw;
        let invalid_name = invalid_pair.conflicts[0].name.replacen("fixture/", "fixture//", 1);
        invalid_pair.conflicts[0].name = invalid_name.clone();
        invalid_pair.files[0].name = invalid_name;
        assert!(!report_ready(&invalid_pair));

        let mut session = ReviewSession::open(7, old.app_id, PathBuf::from("fixture/install"),
            old.clone(), None, DriveLocation::Internal, 10);
        session.login_epoch = 11;
        session.reading.first_visible = Some(old.conflicts[4].name.clone());
        session.click_control(Action(KeepLocalUpload), 11);
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));
        session.set_focus(Continue);
        let card = Rect::from_min_size(pos2(20.0, 30.0), vec2(700.0, 570.0));
        let old_action = session.presentation_identity(1, 7, 11, card, 1.42, true);
        let old_view = session.reading_id();

        let mut next = old.clone();
        next.review = Some(Arc::new(()));
        next.conflicts[10].local_time += 10;
        let target = next.conflicts[10].name.clone();
        next.conflicts.rotate_left(6);
        next.files.reverse();
        assert!(report_ready(&next));
        session.replace_presented_report(next, 12);

        assert_eq!(old_view, session.reading_id());
        assert_ne!(old_action, session.presentation_identity(1, 7, 11, card, 1.42, true));
        assert_eq!(session.reading.reveal.as_deref(), Some(target.as_str()));
        assert_eq!(session.reading.changed.iter().collect::<Vec<_>>(), vec![&target]);
        assert_eq!(session.focused_control(), Action(Cancel));
        assert_eq!(session.selected_source(), None);
        assert_eq!(session.click_control(Continue, 12), None);
        assert_eq!(session.click_control(Continue, 13), None);
        assert!(!session.admits_dispatch(KeepLocalUpload, 7, true, Some(&old)));

        let other = ReviewSession::open(8, old.app_id, PathBuf::from("fixture/other-copy"),
            old, None, DriveLocation::Internal, 12);
        assert_ne!(other.reading_id(), old_view);
        assert!(other.reading.reveal.is_none() && other.reading.changed.is_empty());
    }

    #[test]
    fn w46_cloud_reorder_and_removed_row_keep_a_path_not_a_numeric_index() {
        let old = w46_compare_fixture();
        let anchor = old.conflicts[4].name.clone();
        let mut reading = ReviewReading { first_visible: Some(anchor.clone()), ..Default::default() };
        let mut next = old.clone();
        next.conflicts.reverse();
        next.files.reverse();
        reading.replace_rows(&old, &next);
        assert!(reading.changed.is_empty());
        assert_eq!(reading.reveal.take().as_deref(), Some(anchor.as_str()));
        reading.reflow(false, 640.0, 1.0, 0.0);
        reading.reflow(true, 580.0, 1.5, 246.0);
        assert_eq!(reading.reveal.take().as_deref(), Some(anchor.as_str()));

        next.conflicts.retain(|c| c.name != anchor);
        next.files.retain(|f| f.name != anchor);
        reading.replace_rows(&old, &next);
        assert_eq!(reading.reveal.as_deref(), Some(old.conflicts[5].name.as_str()));
        assert!(reading.changed.is_empty() && reading.first_visible.is_none());
    }

    #[test]
    fn w46_cloud_revealed_row_does_not_scroll_overwrite_warning_or_footer() {
        let mut next = w46_compare_fixture();
        let old = next.clone();
        next.conflicts[10].local_size += 5;
        let target = next.conflicts[10].name.clone();
        let warning = "上传可覆盖云端存档；下载可覆盖本地存档。 Review which copy can be replaced before continuing.";
        for s in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(820.0, 640.0));
            let inner = screen.shrink(28.0 * s);
            let footer_top = inner.bottom() - 44.0 * s;
            let mut reading = ReviewReading::default();
            reading.replace_rows(&old, &next);
            let mut found = false;
            let mut warning_y = None;
            for frame in 0..40 {
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(frame as f64 / 60.0), ..Default::default()
                }, |ui| {
                    let galley = ui.painter().layout(warning.into(), w::font(15.5 * s),
                        Color32::WHITE, inner.width() - 26.0 * s);
                    let pinned = review_warning_rect(inner, footer_top, &galley, s);
                    let body = review_body(inner, inner.top() + 60.0 * s, pinned.top(),
                        16.0 * s, 600.0 * s, 44.0 * s);
                    let strip = body.source_strip.expect("compact sources remain outside the scroll clip");
                    assert!(body.reading.bottom() < strip.top() && strip.bottom() < pinned.top());
                    assert!(review_fully_visible(pinned, inner));
                    assert!((pinned.bottom() - footer_top).abs() < 0.01 && footer_top < inner.bottom());
                    let painter = ui.painter().with_clip_rect(pinned);
                    paint_review_note(&painter, pinned.min, s, "!", galley, Color32::WHITE);
                    review_scroller(ui, body.reading, Id::new("w46-fixture-reading"), 0, 0, s, |ui| {
                        reading.reflow(true, ui.available_width(), s, 0.0);
                        paint_conflict_content(ui, &next, &mut reading, s, Color32::WHITE, Color32::GRAY, Color32::BLUE);
                    });
                });
                textures.finish(&mut output);
                for shape in &output.shapes {
                    if let egui::Shape::Text(text) = &shape.shape {
                        if text.galley.job.text == warning {
                            assert!(!text.galley.elided);
                            assert_eq!(*warning_y.get_or_insert(text.pos.y), text.pos.y);
                        }
                        if text.galley.job.text == target {
                            let area = Rect::from_min_size(text.pos, text.galley.size());
                            found |= area.intersect(shape.clip_rect).is_positive();
                        }
                    }
                }
            }
            assert!(warning_y.is_some() && found, "changed row must be revealed without moving the warning at scale {s}");
        }
    }

    #[test]
    fn w36_cloud_overflow_scrolls_full_note_without_moving_source_or_footer() {
        let note = "Устройство: длинное имя устройства / 2026-12-28 23:59:59 GMT+13:45. 磁盘副本暂不可用。 Wait for the original request to finish; no save was changed. ".repeat(22);
        for (s, keyboard) in [1.0_f32, 1.25, 1.42, 1.5].into_iter()
            .flat_map(|scale| [(scale, false), (scale, true)])
        {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 560.0));
            let inner = view.shrink(28.0 * s);
            let footer = Rect::from_min_max(pos2(inner.left(), inner.bottom() - 54.0 * s), inner.max);
            let mut start = None;
            let mut stable = None;
            let mut tail_seen = false;
            for frame in 0..90 {
                let mut viewport = Rect::ZERO;
                let events = if keyboard && frame > 0 {
                    vec![egui::Event::Key {
                        key: egui::Key::PageDown, physical_key: Some(egui::Key::PageDown),
                        pressed: frame % 2 == 0, repeat: false, modifiers: egui::Modifiers::NONE,
                    }]
                } else { Vec::new() };
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), focused: true, events,
                    time: Some(frame as f64 / 60.0), ..Default::default()
                }, |ui| {
                    let _ = super::super::input::keyboard(ui.ctx(), false);
                    let page = modals::review_page_key(ui);
                    let note = ui.painter().layout(note.clone(), w::font(15.5 * s), Color32::WHITE,
                        inner.width() - 46.0 * s);
                    assert!(!note.elided);
                    let body = review_body(inner, inner.top() + 66.0 * s, footer.top(), 16.0 * s,
                        235.0 * s + note.size().y, 44.0 * s);
                    let sources = body.source_strip.expect("long notes need the compact layout");
                    viewport = body.reading;
                    assert!(review_fully_visible(sources, view) && review_fully_visible(footer, view));
                    assert!(viewport.bottom() < sources.top() && sources.bottom() < footer.top());
                    assert_eq!(*stable.get_or_insert((viewport, sources, footer)), (viewport, sources, footer));
                    ui.painter().rect_filled(sources, 0.0, Color32::BLUE);
                    ui.painter().rect_filled(footer, 0.0, Color32::RED);
                    review_scroller(ui, viewport, Id::new("w36-synthetic-overflow"),
                        if keyboard || frame == 0 { 0 } else { 3 }, page, s, |ui| {
                            let (_, region) = ui.allocate_space(vec2(inner.width() - 20.0 * s, note.size().y + 6.0 * s));
                            paint_review_note(ui.painter(), region.min, s, "!", note, Color32::WHITE);
                        });
                });
                textures.finish(&mut out);
                for shape in &out.shapes {
                    if let egui::Shape::Text(text) = &shape.shape
                        && text.galley.job.text == note
                    {
                        assert!(!text.galley.elided);
                        assert!(viewport.contains_rect(shape.clip_rect));
                        let end = text.pos.y + text.galley.size().y;
                        let initial = *start.get_or_insert(end);
                        tail_seen |= end < initial - 1.0 && end <= viewport.bottom() + 1.0
                            && end >= viewport.top();
                    }
                }
                if tail_seen { break; }
            }
            assert!(tail_seen, "wrapped tail must be readable at {s}, keyboard={keyboard}");
        }
    }

    #[test]
    fn w36_cloud_continue_release_cannot_reuse_another_source_or_geometry() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        session.click_control(Action(KeepLocalUpload), 11);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 450.0));
        let target = Rect::from_center_size(view.center(), vec2(130.0, 45.0));
        let point = target.center();
        let presented = Id::new("w36-continue");
        let event = |pressed| egui::Event::PointerButton {
            pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let mut render = |session: &ReviewSession, time, events| {
            let mut clicked = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), time: Some(time), events, focused: true, ..Default::default()
            }, |ui| {
                clicked = ui.interact(target, session.pointer_control_id(presented, Continue, target), Sense::click()).clicked();
            });
            textures.finish(&mut out);
            clicked
        };
        let old = session.pointer_control_id(presented, Continue, target);
        assert_ne!(old, session.pointer_control_id(presented, Continue, target.translate(vec2(1.0, 0.0))));
        assert!(!render(session, 1.0, vec![egui::Event::PointerMoved(point)]));
        assert!(!render(session, 1.016, vec![event(true)]));
        session.click_control(Action(UseCloudWithBackup), 12);
        // ABA within identical geometry still represents a new decision.
        session.click_control(Action(KeepLocalUpload), 13);
        assert_ne!(old, session.pointer_control_id(presented, Continue, target));
        assert!(!render(session, 1.032, vec![event(false)]));
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));
        assert!(!render(session, 1.400, vec![event(true)]));
        assert!(render(session, 1.416, vec![event(false)]));
        assert_eq!(apply_review_pointer(session, None, false, Some(Continue), 14), Some(KeepLocalUpload));
        assert!(session.selected_source().is_none());
    }

    #[test]
    fn w36_cloud_scrolling_cannot_consume_without_sync_and_b_only_cancels() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        session.login_epoch = 7;
        session.origin = Some(client::LaunchScope {
            owner: session.owner, login_epoch: 7, app_id: session.app_id, turn: 9, phase: client::LaunchPhase::Cloud,
        });
        session.set_focus(Action(PlayWithoutSyncing));
        assert!(session.can_apply(PlayWithoutSyncing));
        let visible = [Action(PlayWithoutSyncing), Action(Cancel)];
        assert_eq!(session.choose_presented_frame_press(
            &[(Press::A, false), (Press::Scroll(2), false)], 12, true, Some(&visible), || {}), None);
        let back = session.choose_presented_frame_press(
            &[(Press::A, false), (Press::B, false)], 13, true, Some(&visible), || {});
        assert_eq!(apply_review_pointer(session, back, true, Some(Action(PlayWithoutSyncing)), 13), Some(Cancel));
        assert!(session.resolving.is_none() && session.held_launch.is_some());
        session.set_focus(Action(PlayWithoutSyncing));
        assert_eq!(session.choose_presented_frame_press(
            &[(Press::A, false)], 14, true, Some(&visible), || {}), Some(PlayWithoutSyncing));
    }

    #[test]
    fn steam_review_long_chinese_timestamp_is_not_elided() {
        let stamp = "2026年10月4日, 11:58:23";
        for (view, s) in [(1280.0, 1.0), (1920.0, 1.5), (800.0, 0.9)] {
            let pad = 40.0 * s;
            let width = cloud_review_width(view, pad, s);
            assert!(width <= view - 2.0 * pad && width <= 920.0 * s);
            let compare = Rect::from_min_size(pos2(4.0, 8.0), vec2((width - 72.0 * s) / 2.0, 156.0 * s));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let theme = ui::Theme::daylight();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let rows = layout_meta_rows(ui.painter(), &theme, s, compare.width(),
                    &[("上次修改时间", stamp.to_owned()), ("总大小", "425 KiB".to_owned())]);
                paint_meta_card(ui.painter(), &theme, s, true, compare, "", "云端存档", &rows, theme.accent);
            });
            textures.finish(&mut out);
            let text = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == stamp => Some(text),
                _ => None,
            }).expect("timestamp painted");
            assert!(!text.galley.elided, "timestamp must fit the measured value column");
            assert!(compare.contains_rect(Rect::from_min_size(text.pos, text.galley.size())));
        }
    }

    #[test]
    fn m29l_cloud_timestamp_keeps_seconds_and_utc_in_both_clock_styles() {
        let unix = 1_791_400_643;
        for lang in i18n::Lang::ALL {
            for use_24h in [false, true] {
                assert_eq!(timestamp_label_with_clock(0, lang, use_24h), "\u{2014}");
                let a = timestamp_label_with_clock(unix, lang, use_24h);
                let b = timestamp_label_with_clock(unix + 1, lang, use_24h);
                assert_ne!(a, b);
                assert!(a.contains(":17:23") && a.ends_with(" UTC"));
                assert!(b.contains(":17:24") && b.ends_with(" UTC"));
            }
        }
        assert_eq!(
            timestamp_label_with_clock(unix, i18n::Lang::SimplifiedChinese, false),
            "2026年10月7日 下午7:17:23 UTC",
        );
    }

    #[test]
    fn w51_cloud_compared_seconds_and_utc_are_distinct_and_fully_measured() {
        let midnight = 1_767_225_600u64;
        let before = timestamp_label(midnight - 1);
        let local = timestamp_label(midnight + 1);
        let cloud = timestamp_label(midnight + 2);
        assert_ne!(local, cloud, "same-minute versions need distinct comparisons");
        assert!(local.contains(":00:01") && local.ends_with(" UTC"));
        assert!(cloud.contains(":00:02") && cloud.ends_with(" UTC"));
        assert!(before.contains(":59:59") && before.ends_with(" UTC"));
        assert!(before.starts_with(ui::date(midnight - 1).as_str())
            && local.starts_with(ui::date(midnight).as_str()));
        assert_eq!(timestamp_label(0), "\u{2014}");

        for steam in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let theme = ui::Theme::daylight();
            let s = 1.5;
            let mut card = Rect::ZERO;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let rows = layout_meta_rows(ui.painter(), &theme, s, 250.0,
                    &[("Local modified", local.clone()), ("Cloud modified", cloud.clone())]);
                card = Rect::from_min_size(pos2(8.0, 8.0), vec2(250.0, meta_card_height(s, &rows)));
                paint_meta_card(ui.painter(), &theme, s, steam, card, "", "Compare", &rows, theme.accent);
            });
            textures.finish(&mut out);
            let bounds = |wanted: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text.as_str() == wanted => {
                    assert!(!t.galley.elided);
                    Some(Rect::from_min_size(t.pos, t.galley.size()))
                }
                _ => None,
            }).expect("complete UTC timestamp painted");
            let first = bounds(&local);
            let second = bounds(&cloud);
            assert!(card.contains_rect(first) && card.contains_rect(second));
            assert!(first.bottom() <= second.top());
        }
    }

    #[test]
    fn w50_cloud_compare_wraps_long_localized_device_and_timestamp_without_overlap() {
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let theme = ui::Theme::daylight();
            let stamp = "2026年12月29日 星期二 23:59:59，协调世界时偏移 +08:00";
            let device = "Внутреннее хранилище тестового устройства с очень длинным названием";
            let mut compare = Rect::ZERO;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let width = 250.0;
                let rows = layout_meta_rows(ui.painter(), &theme, s, width, &[
                    ("上次修改时间", stamp.to_owned()), ("Устройство", device.to_owned()),
                ]);
                compare = Rect::from_min_size(pos2(8.0, 8.0), vec2(width, meta_card_height(s, &rows)));
                paint_meta_card(ui.painter(), &theme, s, true, compare, "", "Local", &rows, theme.accent);
            });
            textures.finish(&mut out);
            let drawn = |wanted| out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text.as_str() == wanted => {
                    assert!(t.galley.rows.len() > 1 && !t.galley.elided);
                    Some(Rect::from_min_size(t.pos, t.galley.size()))
                }
                _ => None,
            }).expect("complete multiline value");
            let modified = drawn(stamp);
            let location = drawn(device);
            assert!(compare.contains_rect(modified) && compare.contains_rect(location));
            assert!(modified.bottom() <= location.top());
        }
    }

    fn sample_report(include_remote: bool) -> CloudReport {
        let mut conflicts = vec![
            CloudConflict {
                name: "saves/slot1.sav".into(),
                local_time: 1_767_225_600,
                cloud_time: 1_767_222_000,
                local_size: 4_096,
                cloud_size: 2_048,
            },
            CloudConflict {
                name: "profile.dat".into(),
                local_time: 1_767_229_200,
                cloud_time: 1_767_225_600,
                local_size: 1_024,
                cloud_size: 1_536,
            },
        ];
        let files = if include_remote {
            vec![
                CloudFile { raw: "saves/slot1.sav".into(), name: "saves/slot1.sav".into(), size: 2_048, size_reported: true, time: 1_767_222_000 },
                CloudFile { raw: "profile.dat".into(), name: "profile.dat".into(), size: 1_536, size_reported: true, time: 1_767_225_600 },
            ]
        } else {
            vec![CloudFile { raw: "saves/slot1.sav".into(), name: "saves/slot1.sav".into(), size: 2_048, size_reported: true, time: 1_767_222_000 }]
        };
        if !include_remote {
            // Preserve the original mixed local-only test intent with the
            // exact actor representation, not an unpaired stale listing.
            conflicts[1].cloud_time = 0;
            conflicts[1].cloud_size = 0;
        }
        CloudReport {
            app_id: 440,
            finished: 1_767_229_300,
            conflicts,
            files,
            review: Some(Arc::new(())),
            ..Default::default()
        }
    }

    #[test]
    fn w52_cloud_capacity_refresh_retires_confirmation_and_allows_a_read_only_recheck() {
        use ConflictAction::*;
        use ReviewControl::*;
        use model::RestoreSpace;
        let mut modal = inert_launch_review();
        let exact = RestoreSpace::Measured { required: 121, available: 121 };
        let short = RestoreSpace::Measured { required: 121, available: 0 };
        let session = modal.session.as_mut().unwrap();
        session.report.bind_restore_space(exact);
        let mut denied = session.report.clone();
        denied.bind_restore_space(short);
        assert!(session.same_receipt(1, 440, &denied));

        assert_eq!(session.click_control(Action(UseCloudWithBackup), 11), None);
        assert_eq!(session.selected_source(), Some(UseCloudWithBackup));
        assert!(!session.admits_dispatch(UseCloudWithBackup, 1, true, Some(&denied)));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let identity = session.presentation_identity(0, 1, 0, screen, 1.0, true);
        let stale_down = session.pointer_control_id(identity, Continue, screen);

        modal.revalidate(12, 1, true, |_| false, None, None, |_| Some(&denied));
        let session = modal.session.as_mut().expect("keep the exact review open");
        assert_eq!(session.report.restore_space(), Some(short));
        assert_ne!(session.pointer_control_id(identity, Continue, screen), stale_down);
        assert_eq!(session.focused_control(), Action(Cancel));
        assert!(!session.control_enabled(Continue));
        assert!(!session.can_apply(UseCloudWithBackup));
        assert!(session.can_apply(KeepLocalUpload));
        assert!(session.can_apply(CheckAgain));
        assert_eq!(session.click_control(Continue, 12), None);

        let mut recovered = denied.clone();
        recovered.bind_restore_space(exact);
        modal.revalidate(13, 1, true, |_| false, None, None, |_| Some(&recovered));
        let session = modal.session.as_mut().unwrap();
        assert_eq!(session.report.restore_space(), Some(exact));
        assert!(!session.can_apply(CheckAgain));
        assert_eq!(session.click_control(Continue, 14), None);
        assert_eq!(session.click_control(Action(UseCloudWithBackup), 14), None);
        assert_eq!(session.click_control(Continue, 14), None);
        assert_eq!(session.click_control(Continue, 15), Some(UseCloudWithBackup));
        assert!(session.admits_dispatch(UseCloudWithBackup, 1, true, Some(&recovered)));
    }

    #[test]
    fn w52_cloud_capacity_change_blocks_either_old_source_at_dispatch() {
        use model::RestoreSpace::{Measured, Unknown};
        for new in [
            Measured { required: 121, available: 121 + 8192 },
            Measured { required: 121, available: 120 },
            Unknown,
        ] {
            let mut modal = inert_launch_review();
            let session = modal.session.as_mut().unwrap();
            session.report.bind_restore_space(Measured { required: 121, available: 121 });
            let mut current = session.report.clone();
            current.bind_restore_space(new);
            for action in [ConflictAction::KeepLocalUpload, ConflictAction::UseCloudWithBackup] {
                assert!(!session.admits_dispatch(action, 1, true, Some(&current)));
            }
            session.refresh_presented_capacity(&current, 12);
            assert_eq!(session.report.restore_space(), Some(new));
            assert!(session.admits_dispatch(ConflictAction::KeepLocalUpload, 1, true, Some(&current)));
            assert_eq!(session.admits_dispatch(ConflictAction::UseCloudWithBackup, 1, true, Some(&current)),
                !new.insufficient());
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_held_copy_retirement_fences_input_and_refuses_same_receipt_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("game");
        std::fs::create_dir(&game).unwrap();
        let state = client::State::default();
        let scope = client::LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11,
            phase: client::LaunchPhase::Cloud };
        let report = sample_report(true);
        let mut modal = ReviewModal::default();
        let source = modal.bind_held_copy(&state, scope, &game, &report).unwrap();
        let drive = DriveLocation::Internal;
        let args = client::LaunchArgs::user(String::new());
        modal.sync_launch_hold(scope.owner, Some((scope.app_id, game.clone(), report.clone(), args, drive)), 10);
        let s = modal.session.as_mut().unwrap();
        s.origin = Some(scope);
        s.login_epoch = scope.login_epoch;
        s.held_copy = Some(source);
        assert!(s.held_copy_current(Some(&game), drive));
        s.click_control(ReviewControl::Action(ConflictAction::KeepLocalUpload), 11);
        assert_eq!(s.selected_source(), Some(ConflictAction::KeepLocalUpload));
        s.hold_cancel_rejected = true;
        assert!(!s.held_copy_current(None, drive), "failed watch still needs the selected install");
        let replacement = temp.path().join("ready");
        #[cfg(windows)]
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::create_dir(&replacement).unwrap();
        std::fs::rename(&game, temp.path().join("retained")).unwrap();
        std::fs::rename(replacement, &game).unwrap();
        assert!(!s.held_copy_current(Some(&game), drive));
        modal.retire_changed_copy(12);
        assert!(modal.session.is_none() && modal.is_open(), "retirement owns this entire input pass");
        assert!(modal.bind_held_copy(&state, scope, &game, &report).is_none(), "Library retains the old ticket");
        assert!(!modal.begin_sync(13) && !modal.is_open());
        let mut fresh = report;
        fresh.review = Some(Arc::new(()));
        assert!(modal.bind_held_copy(&state, scope, &game, &fresh).is_some());

        modal.open_manual(7, 440, game, fresh, drive, 14);
        modal.retire_changed_copy(15);
        assert!(modal.session.is_none() && modal.is_open(), "late manual invalidation fences the frame too");
        assert!(!modal.begin_sync(16) && !modal.is_open());
    }

    #[test]
    fn w53_first_cloud_file_reserves_both_versions_or_switches_to_scrolling() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut report = sample_report(true);
                let original = report.conflicts[0].name.clone();
                let name = "本地/cloud localized directory/".repeat(8) + "slot.save";
                for f in &mut report.files { if f.name == original { f.name = name.clone(); } }
                report.conflicts[0].name = name.clone();
                let mut reading = ReviewReading::default();
                reading.changed.insert(name);
                for scale in [1.0_f32, 1.42, 1.5] {
                    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let width = 460.0;
                        let first = first_conflict_height(ui, &report, &reading, width, scale);
                        let c = &report.conflicts[0];
                        let rect = Rect::from_min_size(screen.min, vec2(width, screen.height()));
                        let mut real = ui.new_child(egui::UiBuilder::new().max_rect(rect)
                            .layout(egui::Layout::top_down(egui::Align::Min)));
                        let row = paint_conflict_file(&mut real, c, report.files.iter().find(|f| f.name == c.name),
                            true, scale, Color32::WHITE, Color32::GRAY, Color32::BLUE);
                        assert!(first >= row.height() && row.height() > 34.0 * scale);
                        let gap = 10.0;
                        let fixed = 100.0;
                        let short = review_body_scroll(rect, 0.0, fixed + first - 1.0 + gap,
                            gap, fixed + first, 44.0, false);
                        let tall = review_body_scroll(rect, 0.0, fixed + first + 2.0 + gap,
                            gap, fixed + first, 44.0, false);
                        assert!(short.source_strip.is_some() && tall.source_strip.is_none());
                    });
                    textures.finish(&mut out);
                    let labels = [t!("Cloud saves"), t!("Local saves")];
                    assert!(labels.iter().all(|label| out.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(text) if text.galley.text() == *label && !text.galley.elided))));
                }
            });
        }
    }

    #[test]
    fn w52_cloud_non_material_space_noise_keeps_a_staged_source_not_a_shortage() {
        use model::RestoreSpace::Measured;
        let mut modal = inert_launch_review();
        let s = modal.session.as_mut().unwrap();
        let capacity = Measured { required: 1 << 20, available: (1 << 20) + 1 };
        s.report.bind_restore_space(capacity);
        assert_eq!(s.click_control(ReviewControl::Action(ConflictAction::UseCloudWithBackup), 11), None);
        let mut newer = s.report.clone();
        newer.bind_restore_space(Measured { required: 1 << 20, available: (1 << 20) + 2 });
        s.refresh_presented_capacity(&newer, 12);
        assert_eq!(s.report.restore_space(), Some(capacity), "compare to last presented capacity");
        assert_eq!(s.click_control(ReviewControl::Continue, 12), Some(ConflictAction::UseCloudWithBackup));
        assert!(s.admits_dispatch(ConflictAction::UseCloudWithBackup, 1, true, Some(&newer)));
        newer.bind_restore_space(Measured { required: 1 << 20, available: (1 << 20) - 1 });
        assert!(!s.admits_dispatch(ConflictAction::UseCloudWithBackup, 1, true, Some(&newer)));
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w52_cloud_open_manual_refresh_requires_a_live_passive_read_of_its_own_copy() {
        use client::{CloudReportSource, Event};
        use ConflictAction::{Cancel, KeepLocalUpload};
        use ReviewControl::{Action, Continue};
        use model::RestoreSpace::{Measured, Unknown};

        let tmp = tempfile::tempdir().unwrap();
        let a_dir = tmp.path().join("a");
        let b_dir = tmp.path().join("b");
        std::fs::create_dir(&a_dir).unwrap();
        std::fs::create_dir(&b_dir).unwrap();
        let old_source = CloudReportSource::capture(7, 9, 440, &a_dir).unwrap();
        let other_source = CloudReportSource::capture(7, 9, 440, &b_dir).unwrap();
        let mut old = sample_report(true);
        old.bind_restore_space(Measured { required: 20, available: 22 });
        let mut fresh = old.clone();
        fresh.review = Some(Arc::new(()));
        fresh.conflicts[0].local_time += 1;
        fresh.bind_restore_space(Unknown);
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        let publish = |state: &mut client::State, source: &CloudReportSource, read, request, report: &CloudReport| {
            state.apply(&Event::CloudSyncing { app_id: 440 });
            state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 9, app_id: 440, read });
            state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 9, app_id: 440,
                report: report.review.clone().unwrap(), origin: None });
            state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
            state.apply(&Event::CloudSourceRead { source: source.clone(), read, request, report: report.clone() });
        };
        publish(&mut state, &old_source, 1, None, &old);
        let mut session = ReviewSession::open(7, 440, a_dir, old.clone(), None, DriveLocation::Internal, 10);
        session.manual_copy = Some((old_source.clone(), 1, Some(23)));
        session.login_epoch = 9;
        assert_eq!(session.click_control(Action(KeepLocalUpload), 11), None);
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));

        let mut refused = session.clone();
        refused.record_manual_retry_enqueue(None, std::time::Instant::now(), 11);
        assert!(!refused.can_apply(KeepLocalUpload));
        publish(&mut state, &other_source, 2, None, &fresh);
        refused.refresh_current_manual_report(&state, 12);
        assert!(refused.manual_retry_unsent && !refused.can_apply(KeepLocalUpload));
        session.refresh_current_manual_report(&state, 12);
        assert!(same_live_report(&session.report, &old), "same AppID on another copy");
        publish(&mut state, &old_source, 3, Some(42), &fresh);
        refused.refresh_current_manual_report(&state, 13);
        assert!(refused.manual_retry_unsent && !refused.can_apply(KeepLocalUpload));
        session.refresh_current_manual_report(&state, 13);
        assert!(same_live_report(&session.report, &old), "never adopt another request's read");
        assert!(!session.admits_dispatch(KeepLocalUpload, 7, true, Some(&fresh)));

        publish(&mut state, &old_source, 4, None, &fresh);
        refused.refresh_current_manual_report(&state, 14);
        assert!(!refused.manual_retry_unsent && refused.can_apply(KeepLocalUpload));
        assert!(refused.selected_source().is_none() && !refused.control_enabled(Continue));
        assert_eq!(refused.focused_control(), Action(Cancel));
        session.refresh_current_manual_report(&state, 14);
        assert!(same_live_report(&session.report, &fresh));
        assert_eq!(session.report.restore_space(), Some(Unknown));
        assert_eq!(session.manual_copy.as_ref().map(|(_, read, visit)| (*read, *visit)), Some((4, Some(23))));
        assert_eq!(session.focused_control(), Action(Cancel));
        assert_eq!(session.selected_source(), None);
        assert_eq!(session.click_control(Continue, 14), None);
        assert_eq!(session.click_control(Action(KeepLocalUpload), 15), None);
        assert_eq!(session.click_control(Continue, 15), None);
        assert_eq!(session.click_control(Continue, 16), Some(KeepLocalUpload));
        assert!(session.admits_dispatch(KeepLocalUpload, 7, true, Some(&fresh)));
    }

    #[test]
    fn w52_cloud_large_text_comparison_stacks_only_the_reading_cards() {
        let (width, gap) = (550.0, 16.0);
        assert!(!stack_review_comparison(width, gap, 1.0));
        assert!(stack_review_comparison(width, gap, 1.5));
        assert!(!stack_review_comparison(800.0, gap, 1.5));
        let (cloud, local) = reading_comparison_cards(width, gap, 208.0, 240.0, true);
        assert_eq!(cloud.width(), width);
        assert_eq!(local.width(), width);
        assert_eq!(local.top() - cloud.bottom(), gap);
        assert_eq!(local.bottom(), 208.0 + gap + 240.0);
        let (cloud, local) = reading_comparison_cards((width - gap) / 2.0, gap, 212.0, 248.0, false);
        assert_eq!(local.left() - cloud.right(), gap);
        assert_eq!(local.right(), width);
        assert_eq!(cloud.bottom(), local.bottom());
    }

    #[test]
    fn w52_capacity_is_bound_to_the_displayed_review_not_steam_quota() {
        use ConflictAction::*;
        use model::RestoreSpace;
        let mut report = sample_report(true);
        report.quota_bytes = u64::MAX;
        report.bind_restore_space(RestoreSpace::Measured { required: 121, available: 120 });
        assert!(!action_allowed(UseCloudWithBackup, &report, true));
        assert!(matches!(cloud_restore_choice(&report), client::cloud::ConflictChoice::Cancel));
        for action in [Cancel, CheckAgain, KeepLocalUpload] {
            assert!(action_allowed(action, &report, true));
        }
        let mut next = report.clone();
        assert_eq!(report.restore_space(), next.restore_space());
        next.app_id += 1;
        assert_eq!(next.restore_space(), None);
        next.app_id = report.app_id;
        next.review = Some(Arc::new(())); // same game, different account / generation
        assert_eq!(next.restore_space(), None);
        next.bind_restore_space(RestoreSpace::Unknown);
        assert!(action_allowed(UseCloudWithBackup, &next, true));
        next.review = None;
        assert!(!action_allowed(UseCloudWithBackup, &next, true));
    }

    #[test]
    fn m28v_missing_cloud_recheck_failure_requires_a_fresh_source_and_continue() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = ReviewModal::default();
        let old = sample_local_only_report();
        modal.open_manual(7, old.app_id, PathBuf::from("synthetic/copy"), old.clone(), DriveLocation::SdCard, 10);
        let now = std::time::Instant::now();
        let s = modal.session.as_mut().unwrap();
        assert!(s.can_apply(CheckAgain) && !s.can_apply(UseCloudWithBackup));
        assert_eq!(s.focused_control(), Action(Cancel));
        assert_eq!(s.click_control(Action(KeepLocalUpload), 11), None); // stage only
        assert_eq!(s.selected_source(), Some(KeepLocalUpload));
        assert_eq!(s.click_control(Action(CheckAgain), 12), Some(CheckAgain));
        s.record_manual_retry_enqueue(None, now, 12); // queue refused, not a receipt
        assert_eq!(s.footer_controls(), [Action(Cancel), Action(CheckAgain)]);
        assert_eq!(s.focused_control(), Action(Cancel));
        assert_eq!(s.selected_source(), None);
        assert!(!s.can_apply(KeepLocalUpload) && !s.can_apply(UseCloudWithBackup));
        assert!(!s.admits_dispatch(KeepLocalUpload, 7, true, Some(&old)));
        assert_eq!(s.click_control(Action(CheckAgain), 12), None);
        assert_eq!(s.click_control(Action(CheckAgain), 13), Some(CheckAgain));
        s.record_manual_retry_enqueue(Some(72), now, 13);
        assert_eq!(s.actions(), [Cancel]);
        s.finish_manual_recheck_unconfirmed(14, true);
        assert_eq!(s.actions(), [Cancel, CheckAgain]);
        assert_eq!(s.handle_press(Press::B, 15), Some(Cancel));

        // A later verified comparison must never use the pre-retry draft.
        let new = sample_report(true);
        modal.revalidate(16, 7, true, |_| false, None, None, |_| Some(&new));
        let s = modal.session.as_mut().unwrap();
        assert!(s.same_receipt(7, new.app_id, &new) && s.can_apply(UseCloudWithBackup));
        assert_eq!(s.focused_control(), Action(Cancel));
        assert!(!s.control_enabled(Continue));
        assert_eq!(s.click_control(Action(UseCloudWithBackup), 16), None);
        assert_eq!(s.selected_source(), None);
        assert_eq!(s.click_control(Action(UseCloudWithBackup), 17), None);
        assert_eq!(s.click_control(Continue, 17), None);
        assert_eq!(s.click_control(Continue, 18), Some(UseCloudWithBackup));
        assert_eq!(s.click_control(Continue, 19), None);
    }

    #[test]
    fn m28v_measured_recovery_footer_keeps_read_only_gamepad_retry_at_large_text() {
        use ConflictAction::*;
        use ReviewControl::*;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(980.0, 720.0));
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                for (steam, text_s) in [(true, 1.0), (true, 1.5), (false, 1.0), (false, 1.5)] {
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let mut session = ReviewSession::open(7, 440, PathBuf::from("synthetic/copy"),
                            sample_local_only_report(), None, DriveLocation::Internal, 10);
                        let cancel = Action(Cancel);
                        let retry = Action(CheckAgain);
                        let width = 430.0;
                        let recovery = [(cancel, cancel.label()), (retry, retry.label())];
                        let long = format!("{} ", KeepLocalUpload.label()).repeat(12);
                        let labels = [(Continue, long.as_str()), recovery[0], recovery[1]];
                        let (_, budget) = measure_review_footer(ui, &recovery, width, 1.0, text_s, steam);
                        let (buttons, h, restricted) = fit_review_footer(ui, &labels, width, 1.0, text_s, steam, budget, budget);
                        assert!(restricted && h <= budget);
                        assert_eq!(buttons.iter().map(|b| b.control).collect::<Vec<_>>(), [cancel, retry]);
                        let inner = Rect::from_min_size(pos2(16.0, 16.0), vec2(width, 600.0));
                        let offset = vec2(inner.left(), inner.bottom() - h);
                        let body = review_body_scroll(inner, 85.0, offset.y - 52.0, 10.0, 920.0, 60.0, true);
                        let strip = body.source_strip.unwrap();
                        let targets = painted_review_targets(&session,
                            [(UseCloudWithBackup, strip), (KeepLocalUpload, strip)],
                            strip, &buttons, offset, inner, false);
                        assert_eq!(targets.iter().map(|(c, _)| *c).collect::<Vec<_>>(), [cancel, retry]);
                        let (a, b) = (targets[0].1, targets[1].1);
                        assert!(buttons.iter().all(|b| b.label_complete));
                        assert!(!a.intersect(b).is_positive() && body.reading.bottom() <= strip.top());
                        assert!(strip.bottom() < a.top().min(b.top()) && inner.contains_rect(a) && inner.contains_rect(b));
                        let dir = if a.top() == b.top() { Dir::Right } else { Dir::Down };
                        let mut press = |batch: &[(Press, bool)], frame| session.route_review_press_in_presentation(
                            batch, frame, true, true, ReviewPresentation::Painted(&targets), || {});
                        assert_eq!(press(&[(Press::Move(dir), false), (Press::A, false)], 11), None);
                        assert_eq!(press(&[(Press::A, true)], 12), None);
                        assert_eq!(press(&[(Press::A, false)], 13), Some(CheckAgain));
                        assert_eq!(press(&[(Press::A, false), (Press::B, false)], 14), Some(Cancel));
                        assert_eq!(session.selected_source(), None);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut output);
                }
            });
        }
    }

    fn sample_local_only_report() -> CloudReport {
        CloudReport {
            app_id: 440,
            finished: 1_767_229_300,
            conflicts: vec![CloudConflict {
                name: "profile.dat".into(),
                local_time: 1_767_229_200,
                cloud_time: 0,
                local_size: 1_024,
                cloud_size: 0,
            }],
            files: Vec::new(),
            review: Some(Arc::new(())),
            ..Default::default()
        }
    }

    // The ordinary successful fixture has a measured target; recovery-specific
    // cases explicitly model an absent, unknown or insufficient measurement.
    fn sample_report_with_space() -> CloudReport {
        let mut report = sample_report(true);
        report.bind_restore_space(model::RestoreSpace::Measured { required: 8_192, available: 16_384 });
        report
    }

    fn inert_launch_review() -> ReviewModal {
        let mut modal = ReviewModal::default();
        modal.sync_launch_hold(
            1,
            Some((
                440,
                PathBuf::from("synthetic-cloud-review"),
                sample_report_with_space(),
                client::LaunchArgs::user(String::new()),
                DriveLocation::Internal,
            )),
            10,
        );
        modal
    }

    fn inert_request_sink(modal: &ReviewModal, choice: Option<ConflictAction>) -> Vec<ConflictAction> {
        choice
            .filter(|action| modal.session.as_ref().is_some_and(|session| session.can_apply(*action)))
            .into_iter()
            .collect()
    }

    #[test]
    fn review_frame_cancel_beats_confirm_and_pointer_without_touching_saves() {
        use ConflictAction::*;
        use ReviewControl::*;
        for buttons in [
            &[(Press::A, false), (Press::B, false)][..],
            &[(Press::B, false), (Press::A, false)][..],
            &[(Press::B, false)][..],
        ] {
            let mut modal = inert_launch_review();
            let session = modal.session.as_mut().unwrap();
            assert_eq!(session.click_control(Action(UseCloudWithBackup), 11), None);
            session.move_focus(Dir::Down);
            assert_eq!(session.focused_control(), Continue);
            let hardware = modal.choose_frame_press(buttons, 12, || {});
            let merged = apply_review_pointer(modal.session.as_mut().unwrap(), hardware, true,
                Some(Action(KeepLocalUpload)), 12);
            assert_eq!(inert_request_sink(&modal, merged), [Cancel]);
            let session = modal.session.as_ref().unwrap();
            assert!(session.pending_source.is_none());
            assert!(session.held_launch.is_some() && session.resolving.is_none());
        }

        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        assert_eq!(session.click_control(Action(UseCloudWithBackup), 11), None);
        session.move_focus(Dir::Down);
        let hardware = modal.choose_frame_press(&[(Press::A, false)], 12, || {});
        assert_eq!(hardware, Some(UseCloudWithBackup));
        assert_eq!(apply_review_pointer(modal.session.as_mut().unwrap(), hardware, true,
            Some(Action(Cancel)), 12), Some(Cancel));
    }

    #[test]
    fn w51_cancel_via_a_b_or_pointer_retires_source_even_if_review_is_retained() {
        use ConflictAction::*;
        use ReviewControl::*;
        for input in 0..3 {
            let mut modal = inert_launch_review();
            let session = modal.session.as_mut().unwrap();
            assert_eq!(session.click_control(Action(UseCloudWithBackup), 11), None);
            assert_eq!(session.selected_source(), Some(UseCloudWithBackup));
            assert!(session.control_enabled(Continue));
            let chosen = match input {
                0 => {
                    session.set_focus(Action(Cancel));
                    session.handle_press(Press::A, 12)
                }
                1 => session.handle_press(Press::B, 12),
                2 => apply_review_pointer(session, None, false, Some(Action(Cancel)), 12),
                _ => unreachable!(),
            };
            assert_eq!(chosen, Some(Cancel));
            assert_eq!(session.focused_control(), Action(Cancel));
            assert!(session.pending_source.is_none());
            assert!(!session.control_enabled(Continue));

            // A failed cancellation send keeps the held review open. It may
            // offer the same choices, but cannot reuse the abandoned source.
            session.hold_cancel_failed = true;
            assert_eq!(session.click_control(Continue, 13), None);
            assert!(session.pending_source.is_none());
            assert!(session.held_launch.is_some() && session.resolving.is_none());
            if input == 0 {
                assert_eq!(session.handle_press(Press::A, 14), None,
                    "A-only Cancel retains the existing confirm latch");
            }
            assert_eq!(inert_request_sink(&modal, chosen), [Cancel]);
        }
    }

    #[test]
    fn w10_st03_sources_only_stage_latest_choice_and_continue_emits_once() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        assert_eq!(session.footer_controls(), [Continue, Action(Cancel), Action(PlayWithoutSyncing)]);
        assert!(!session.control_enabled(Continue));
        assert_eq!(session.click_control(Continue, 10), None);
        assert_eq!(session.click_control(Continue, 11), None);
        assert_eq!(session.click_control(Action(UseCloudWithBackup), 11), None);
        assert_eq!(session.selected_source(), Some(UseCloudWithBackup));
        assert_eq!(session.click_control(Action(KeepLocalUpload), 12), None);
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));
        assert_eq!(session.click_control(Continue, 12), None, "same source-selection frame cannot commit");
        let report = session.report.clone();
        let mut requests = Vec::new();
        for frame in [13, 13, 14, 15] {
            if let Some(action) = session.click_control(Continue, frame)
                && session.admits_dispatch(action, 1, true, Some(&report))
            {
                requests.push(action);
            }
        }
        assert_eq!(requests, [KeepLocalUpload]);
        assert!(session.selected_source().is_none());
        assert!(session.resolving.is_none() && session.held_launch.is_some());
    }

    #[test]
    fn w47_cloud_review_cover_gap_retires_staged_choice_and_return_batch() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        assert!(!session.observe_presentation(10, true));
        assert!(!session.observe_presentation(11, true));
        assert_eq!(session.click_control(Action(KeepLocalUpload), 11), None);
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));
        assert!(!session.observe_presentation(11, true)); // same-frame discarded/repaint pass
        assert!(session.observe_presentation(14, true)); // intervening PIN cover skipped renderer
        assert!(session.selected_source().is_none());
        assert_eq!(session.focused_control(), Action(Cancel));
        assert_eq!(session.click_control(Continue, 14), None);
        assert_eq!(session.click_control(Action(Cancel), 14), None);
        assert!(!session.observe_presentation(15, true));
        assert_eq!(session.click_control(Action(UseCloudWithBackup), 15), None);
        assert_eq!(session.selected_source(), Some(UseCloudWithBackup));
        assert!(session.observe_presentation(16, false));
        assert!(session.selected_source().is_none() && session.held_launch.is_some());
        assert!(session.observe_presentation(17, true));
        assert_eq!(session.click_control(Action(Cancel), 17), None);
        assert!(!session.observe_presentation(18, true));
        assert_eq!(session.click_control(Action(Cancel), 18), Some(Cancel));
    }

    #[test]
    fn w52_cloud_consecutive_scope_change_retires_choice_and_cancel_contact() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        let scope = (41, 1, 9);
        assert!(!session.observe_presentation(10, true));
        assert!(!session.observe_input_scope(10, scope.0, scope.1, scope.2));
        assert!(!session.observe_presentation(11, true));
        assert!(!session.observe_input_scope(11, scope.0, scope.1, scope.2));
        assert_eq!(session.click_control(Action(KeepLocalUpload), 11), None);
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));
        // Same report, consecutive paints, but a new root focus visit.
        assert!(!session.observe_presentation(12, true));
        assert!(session.observe_input_scope(12, 42, scope.1, scope.2));
        assert_eq!(session.focused_control(), Action(Cancel));
        assert_eq!(session.selected_source(), None);
        assert_eq!(session.click_control(Continue, 12), None);
        assert_eq!(session.click_control(Action(KeepLocalUpload), 12), None);
        assert!(!session.observe_input_scope(13, 42, scope.1, scope.2));
        assert_eq!(session.click_control(Continue, 13), None);
        assert_eq!(session.click_control(Action(UseCloudWithBackup), 13), None);
        assert_eq!(session.selected_source(), Some(UseCloudWithBackup));
        assert_eq!(session.click_control(Continue, 14), Some(UseCloudWithBackup));
        // Cancel with no staged source must still retire an old contact.
        let rect = Rect::from_min_size(pos2(5.0, 5.0), vec2(200.0, 100.0));
        let id = Id::new("synthetic-cloud-contact");
        let old = session.pointer_control_id(id, Action(KeepLocalUpload), rect);
        assert_eq!(session.handle_press(Press::B, 15), Some(Cancel));
        session.hold_cancel_failed = true;
        assert_ne!(old, session.pointer_control_id(id, Action(KeepLocalUpload), rect));
        assert_eq!(session.selected_source(), None);
    }

    #[test]
    fn w52_cloud_size_provenance_change_invalidates_even_same_arc_choice() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        assert_eq!(session.click_control(Action(KeepLocalUpload), 11), None);
        let mut newer = session.report.clone();
        newer.files[0].size_reported = false;
        assert!(Arc::ptr_eq(session.report.review.as_ref().unwrap(), newer.review.as_ref().unwrap()));
        assert!(report_ready(&newer));
        assert_ne!(ConflictSummary::from_report(&session.report, session.drive).cloud_size_label(),
            ConflictSummary::from_report(&newer, session.drive).cloud_size_label());
        assert!(!session.same_receipt(1, 440, &newer));
        assert!(!session.admits_dispatch(KeepLocalUpload, 1, true, Some(&newer)));
        modal.revalidate(12, 1, true, |_| false, None, None, |_| Some(&newer));
        assert!(!modal.is_open());
    }

    #[test]
    fn w10_st03_owner_receipt_and_focus_loss_retire_a_staged_source() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let report = modal.session.as_ref().unwrap().report.clone();
        let session = modal.session.as_mut().unwrap();
        session.click_control(Action(UseCloudWithBackup), 11);
        let choice = session.click_control(Continue, 12).unwrap();
        for (owner, online, latest) in [(2, true, Some(&report)), (1, false, Some(&report)),
            (1, true, None)]
        {
            assert!(!session.admits_dispatch(choice, owner, online, latest));
        }
        let newer = sample_report(true);
        assert!(!session.admits_dispatch(choice, 1, true, Some(&newer)));

        session.click_control(Action(KeepLocalUpload), 13);
        session.reset_controls(14);
        assert_eq!(session.click_control(Continue, 14), None);
        assert_eq!(session.click_control(Continue, 15), None);
        assert_eq!(session.click_control(Action(UseCloudWithBackup), 15), None);
        assert_eq!(session.selected_source(), Some(UseCloudWithBackup));
        modal.revalidate(16, 1, true, |_| false, None, None, |_| Some(&newer));
        assert!(!modal.is_open());
    }

    #[test]
    fn review_frame_resolving_or_invalid_receipt_never_upgrades_a_stale_intent() {
        use ConflictAction::*;
        let mut modal = inert_launch_review();
        assert_eq!(
            modal.session.as_ref().unwrap().actions(),
            [Cancel, KeepLocalUpload, UseCloudWithBackup, PlayWithoutSyncing]
        );

        let session = modal.session.as_mut().unwrap();
        session.begin_resolving(UseCloudWithBackup);
        assert_eq!(session.actions(), [Cancel]);
        let stale_pointer = ReviewControl::Action(KeepLocalUpload);
        let staged = apply_review_pointer(session, None, false, Some(stale_pointer), 11);
        assert!(inert_request_sink(&modal, staged).is_empty());

        modal.session.as_mut().unwrap().resolving.as_mut().unwrap().error = Some("synthetic failure".into());
        assert_eq!(modal.session.as_ref().unwrap().actions(), [Cancel, CheckAgain]);
        let session = modal.session.as_mut().unwrap();
        let staged = apply_review_pointer(session, None, false, Some(stale_pointer), 12);
        assert!(staged.is_none());
        let retry = ReviewControl::Action(CheckAgain);
        let requested = apply_review_pointer(session, None, false, Some(retry), 12);
        assert_eq!(inert_request_sink(&modal, requested), [CheckAgain]);

        let session = modal.session.as_mut().unwrap();
        session.report.review = None;
        assert_eq!(session.actions(), [Cancel]);
        let requested = apply_review_pointer(session, None, false, Some(retry), 13);
        assert!(inert_request_sink(&modal, requested).is_empty());
        let hardware = modal.choose_frame_press(&[(Press::A, false), (Press::B, false)], 12, || {});
        assert_eq!(inert_request_sink(&modal, hardware), [Cancel]);
    }

    #[test]
    fn inherited_opening_frame_navigation_cannot_arm_an_overwrite() {
        let mut modal = inert_launch_review();
        let stale = [(Press::Move(Dir::Right), false), (Press::Move(Dir::Down), true), (Press::A, false)];
        let mut moves = 0;
        assert_eq!(modal.choose_frame_press(&stale, 10, || moves += 1), None);
        assert_eq!(moves, 0);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        assert_eq!(modal.handle_press(Press::A, 11), Some(ConflictAction::Cancel));
    }

    #[test]
    fn conflict_modal_defaults_focus_to_cancel_and_blocks_stale_open_frame_confirm() {
        let report = sample_report(true);
        let mut modal = ReviewModal::default();
        modal.open_manual(
            76561198000000001,
            440,
            PathBuf::from("/run/media/sd0/SteamLibrary/steamapps/common/Game"),
            report,
            DriveLocation::SdCard,
            10,
        );
        assert!(modal.is_open());
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Pressing A on the opening frame is ignored (no accidental activation).
        assert_eq!(modal.handle_press(Press::A, 10), None);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Empty Continue is skipped to the left. Down does not wrap.
        assert_eq!(modal.handle_press(Press::Move(Dir::Left), 11), None);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        assert_eq!(modal.handle_press(Press::Move(Dir::Down), 11), None);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Pressing A on the next frame with default focus chooses Cancel (non-destructive).
        assert_eq!(modal.handle_press(Press::A, 11), Some(ConflictAction::Cancel));
        // Back from the previous surface cannot cancel the opening review.
        assert_eq!(modal.handle_press(Press::B, 10), None);
        assert_eq!(modal.handle_press(Press::B, 12), Some(ConflictAction::Cancel));
    }

    #[test]
    fn conflict_modal_navigates_explicit_actions_and_respects_cloud_copy_guard() {
        use ConflictAction::*;
        let mut modal = ReviewModal::default();
        let dir = PathBuf::from("synthetic/game");
        modal.open_manual(17, 440, dir.clone(), sample_report(true), DriveLocation::Internal, 5);
        assert_eq!(modal.focused(), Some(Cancel));
        assert_eq!(modal.handle_press(Press::Move(Dir::Up), 6), None);
        assert_eq!(modal.focused(), Some(UseCloudWithBackup));
        assert_eq!(modal.handle_press(Press::A, 6), None);
        assert_eq!(modal.handle_press(Press::Move(Dir::Right), 7), None);
        assert_eq!(modal.focused(), Some(KeepLocalUpload));
        assert_eq!(modal.handle_press(Press::A, 7), None);
        assert_eq!(modal.handle_press(Press::Move(Dir::Down), 8), None);
        assert_eq!(modal.session.as_ref().unwrap().focused_control(), ReviewControl::Continue);
        assert_eq!(modal.handle_press(Press::A, 8), Some(KeepLocalUpload));
        assert_eq!(modal.handle_press(Press::B, 8), Some(Cancel));

        modal.open_manual(17, 440, dir.clone(), sample_local_only_report(), DriveLocation::Internal, 20);
        modal.handle_press(Press::Move(Dir::Up), 21);
        assert_eq!(modal.focused(), Some(KeepLocalUpload));
        modal.handle_press(Press::Move(Dir::Left), 21);
        assert_eq!(modal.focused(), Some(KeepLocalUpload));
        assert_eq!(modal.handle_press(Press::A, 21), None);

        modal.open_manual(17, 440, dir, sample_report(false), DriveLocation::Internal, 30);
        modal.handle_press(Press::Move(Dir::Up), 31);
        assert_eq!(modal.focused(), Some(UseCloudWithBackup));
        assert_eq!(modal.handle_press(Press::A, 31), None);
        modal.handle_press(Press::Move(Dir::Down), 32);
        assert_eq!(modal.handle_press(Press::A, 32), Some(UseCloudWithBackup));
    }

    #[test]
    fn new_receipt_resets_focus_back_to_cancel() {
        let mut modal = ReviewModal::default();
        let dir = PathBuf::from("/run/media/sd0/SteamLibrary/steamapps/common/Game");
        modal.open_manual(76561198000000001, 440, dir.clone(), sample_report(true), DriveLocation::SdCard, 1);
        modal.handle_press(Press::Move(Dir::Up), 2);
        assert_eq!(modal.focused(), Some(ConflictAction::UseCloudWithBackup));
        assert_eq!(modal.handle_press(Press::A, 2), None);

        // A refreshed report with a new receipt must reset focus back to Cancel.
        modal.open_manual(76561198000000001, 440, dir, sample_report(true), DriveLocation::SdCard, 3);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        assert_eq!(modal.handle_press(Press::A, 3), None);
    }

    #[test]
    fn summary_aggregates_metadata_and_classifies_internal_vs_sd_card() {
        let report = sample_report(true);
        let summary = ConflictSummary::from_report(&report, DriveLocation::SdCard);
        assert_eq!(summary.local_file_count, 2);
        assert_eq!(summary.local_latest_time, 1_767_229_200);
        assert_eq!(summary.local_total_bytes, 5_120);
        assert_eq!(summary.cloud_file_count, 2);
        assert_eq!(summary.cloud_latest_time, 1_767_225_600);
        assert_eq!(summary.cloud_total_bytes, 3_584);
        assert_eq!(summary.drive, DriveLocation::SdCard);
        assert!(summary.can_use_cloud);

        let partial = ConflictSummary::from_report(&sample_report(false), DriveLocation::Internal);
        assert_eq!(partial.local_file_count, 2);
        assert_eq!(partial.cloud_file_count, 1);
        assert_eq!(partial.cloud_total_bytes, 2_048);
        assert!(partial.can_use_cloud);

        let local_only_summary = ConflictSummary::from_report(&sample_local_only_report(), DriveLocation::Internal);
        assert_eq!(local_only_summary.local_file_count, 1);
        assert_eq!(local_only_summary.cloud_file_count, 0);
        assert_eq!(local_only_summary.cloud_total_bytes, 0);
        assert!(!local_only_summary.can_use_cloud);

        let steam_root = Path::new("/home/deck/.local/share/Steam");
        assert_eq!(
            DriveLocation::classify(
                Path::new("/home/deck/.local/share/Steam/steamapps/common/Hades"),
                steam_root,
                None,
            ),
            DriveLocation::Internal
        );
        assert_eq!(
            DriveLocation::classify(
                Path::new("/run/media/mmcblk0p1/steamapps/common/Hades"),
                steam_root,
                None,
            ),
            DriveLocation::SdCard
        );
        assert_eq!(
            DriveLocation::classify(
                Path::new("/media/sdcard/SteamLibrary/steamapps/common/Hades"),
                steam_root,
                None,
            ),
            DriveLocation::SdCard
        );
        assert_eq!(
            DriveLocation::classify(
                Path::new("/custom/library/steamapps/common/Hades"),
                steam_root,
                Some(Path::new("/run/media/deck/SDCard")),
            ),
            DriveLocation::SdCard
        );
    }

    #[test]
    fn launch_hold_defaults_to_cancel_and_closes_on_account_or_receipt_invalidation() {
        let owner = 76561198000000001;
        let dir = PathBuf::from("/run/media/sd0/SteamLibrary/steamapps/common/Game");
        let report = sample_report_with_space();
        let mut modal = ReviewModal::default();

        modal.sync_launch_hold(
            owner,
            Some((440, dir.clone(), report.clone(), client::LaunchArgs::user(String::new()), DriveLocation::SdCard)),
            10,
        );
        assert!(modal.is_open());
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // The visible bypass action is unavailable without a scoped actor command.
        modal.handle_press(Press::Move(Dir::Right), 11);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Re-syncing the same receipt keeps the current focus.
        modal.sync_launch_hold(
            owner,
            Some((440, dir.clone(), report.clone(), client::LaunchArgs::user(String::new()), DriveLocation::SdCard)),
            12,
        );
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Switching accounts or going offline closes the modal safely.
        modal.revalidate(50, owner + 1, true, |_| false, None, None, |_| Some(&report));
        assert!(!modal.is_open());

        // Manual review closes if the underlying report receipt changes or conflicts clear.
        modal.open_manual(owner, 440, dir, report.clone(), DriveLocation::SdCard, 20);
        assert!(modal.is_open());
        let newer = sample_report(true);
        modal.revalidate(50, owner, true, |_| false, None, None, |_| Some(&newer));
        assert!(!modal.is_open());
    }

    #[test]
    fn file_preview_formatting_handles_empty_trailing_control_and_long_names() {
        assert_eq!(preview_conflicts(0, 4), (0, 0));
        assert_eq!(preview_conflicts(3, 4), (3, 0));
        assert_eq!(preview_conflicts(9, 3), (3, 6));
        assert_eq!(preview_conflicts(5, 0), (0, 5));

        assert_eq!(file_display_name("", 12), "—");
        assert_eq!(file_display_name("///", 12), "—");
        assert_eq!(file_display_name("saves/slot1.sav", 32), "slot1.sav");
        assert_eq!(file_display_name("%WinMyDocuments%My Games/X/save1.sav", 32), "save1.sav");
        assert_eq!(file_display_name("saves/subdir/", 32), "subdir");
        assert_eq!(file_display_name("C:\\Users\\me\\save.dat", 32), "save.dat");
        assert_eq!(file_display_name("line\nbreak\u{0007}.sav", 32), "line break .sav");

        let long = "abcdefghijklmnopqrstuvwxyz0123456789.sav";
        let shown = file_display_name(long, 10);
        assert_eq!(shown.chars().count(), 10);
        assert!(shown.ends_with('…'));
        assert!(!shown.contains("0123456789"));

        let unicode = file_display_name("保存文件保存文件保存文件.sav", 8);
        assert_eq!(unicode.chars().count(), 8);
        assert!(unicode.ends_with('…'));
        assert_eq!(file_display_name("save.sav", 0), "…");
        assert_eq!(file_display_name("", 0), "—");

        assert!(file_count_label(0).contains('0'));
        assert!(file_count_label(1).contains('1'));
        assert!(file_count_label(usize::MAX).contains(&usize::MAX.to_string()));
        let extra = extra_files_label(3).expect("overflow label");
        assert!(extra.contains('3'));
        assert!(extra_files_label(0).is_none());
    }

    #[test]
    fn summary_handles_empty_reports_and_saturating_totals() {
        let empty = CloudReport::default();
        let summary = ConflictSummary::from_report(&empty, DriveLocation::Internal);
        assert_eq!(summary.local_file_count, 0);
        assert_eq!(summary.local_latest_time, 0);
        assert_eq!(summary.local_total_bytes, 0);
        assert_eq!(summary.cloud_file_count, 0);
        assert_eq!(summary.cloud_latest_time, 0);
        assert_eq!(summary.cloud_total_bytes, 0);
        assert!(!summary.can_use_cloud);
        assert_eq!(timestamp_label(0), "—");
        assert!(!timestamp_label(1_767_225_600).is_empty());

        let huge = u64::MAX;
        let report = CloudReport {
            app_id: 440,
            conflicts: vec![
                CloudConflict {
                    name: "a.sav".into(),
                    local_time: 10,
                    cloud_time: 5,
                    local_size: huge,
                    cloud_size: huge,
                },
                CloudConflict {
                    name: "b.sav".into(),
                    local_time: 20,
                    cloud_time: 15,
                    local_size: huge,
                    cloud_size: 10,
                },
            ],
            files: vec![
                CloudFile { raw: "a.sav".into(), name: "a.sav".into(), size: huge, size_reported: true, time: 5 },
                CloudFile { raw: "b.sav".into(), name: "b.sav".into(), size: 10, size_reported: true, time: 15 },
            ],
            review: Some(Arc::new(())),
            ..Default::default()
        };
        let summary = ConflictSummary::from_report(&report, DriveLocation::SdCard);
        assert_eq!(summary.local_total_bytes, u64::MAX);
        assert_eq!(summary.cloud_total_bytes, u64::MAX);
        assert_eq!(summary.cloud_size_label(), "\u{2014}");
        assert_eq!(summary.local_latest_time, 20);
        assert_eq!(summary.cloud_latest_time, 15);
        assert!(summary.can_use_cloud);

        let mut duplicated = CloudReport {
            conflicts: vec![
                CloudConflict { name: "a.sav".into(), ..Default::default() },
                CloudConflict { name: String::new(), ..Default::default() },
                CloudConflict { name: "a.sav".into(), ..Default::default() },
                CloudConflict { name: "b.sav".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        duplicated.files.push(CloudFile { raw: "a.sav".into(), name: "a.sav".into(), size: 1, time: 1, ..Default::default() });
        assert_eq!(conflict_names(&duplicated), vec!["a.sav".to_string(), "b.sav".to_string()]);
        assert!(!action_allowed(ConflictAction::KeepLocalUpload, &duplicated, false));
    }

    #[test]
    fn rapid_confirm_spam_requires_explicit_move_between_presses() {
        let mut modal = ReviewModal::default();
        modal.open_manual(
            76561198000000002,
            440,
            PathBuf::from("/home/deck/Game"),
            sample_report(true),
            DriveLocation::Internal,
            1,
        );
        modal.handle_press(Press::Move(Dir::Up), 2);
        assert_eq!(modal.focused(), Some(ConflictAction::UseCloudWithBackup));
        assert_eq!(modal.handle_press(Press::A, 2), None);

        modal.handle_press(Press::Move(Dir::Down), 2);
        assert_eq!(modal.handle_press(Press::A, 2), None, "same-frame source and Continue do not submit");
        assert_eq!(modal.handle_press(Press::A, 3), Some(ConflictAction::UseCloudWithBackup));
        // Spam on the same frame or later frames is ignored.
        assert_eq!(modal.handle_press(Press::A, 3), None);
        assert_eq!(modal.handle_press(Press::A, 4), None);
        assert_eq!(modal.handle_press(Press::A, 100), None);

        // Back/Escape remains an immediate safe cancellation.
        assert_eq!(modal.handle_press(Press::B, 101), Some(ConflictAction::Cancel));

        // A fresh source selection is required before the next Continue.
        assert_eq!(modal.handle_press(Press::Move(Dir::Up), 102), None);
        assert_eq!(modal.handle_press(Press::Move(Dir::Right), 102), None);
        assert_eq!(modal.focused(), Some(ConflictAction::KeepLocalUpload));
        assert_eq!(modal.handle_press(Press::A, 102), None);
        assert_eq!(modal.handle_press(Press::Move(Dir::Down), 103), None);
        assert_eq!(modal.handle_press(Press::A, 103), Some(ConflictAction::KeepLocalUpload));
        assert_eq!(modal.handle_press(Press::A, 103), None);
    }

    #[test]
    fn stale_or_partial_reports_can_only_cancel() {
        let local_only = sample_local_only_report();
        assert!(!action_allowed(ConflictAction::UseCloudWithBackup, &local_only, false));
        assert!(action_allowed(ConflictAction::KeepLocalUpload, &local_only, false));
        assert!(!action_allowed(ConflictAction::PlayWithoutSyncing, &local_only, false));
        assert!(action_allowed(ConflictAction::Cancel, &local_only, false));

        let mixed = sample_report(false);
        assert!(action_allowed(ConflictAction::UseCloudWithBackup, &mixed, false));
        assert!(action_allowed(ConflictAction::KeepLocalUpload, &mixed, false));
        assert!(!action_allowed(ConflictAction::PlayWithoutSyncing, &mixed, false));
        assert!(action_allowed(ConflictAction::Cancel, &mixed, false));

        let mut empty_name = sample_report(true);
        empty_name.conflicts[0].name.clear();
        assert!(!action_allowed(ConflictAction::KeepLocalUpload, &empty_name, false));
        assert!(!action_allowed(ConflictAction::UseCloudWithBackup, &empty_name, false));

        let mut errored = sample_report(true);
        errored.errors.push(("x".into(), "failed".into()));
        assert!(!action_allowed(ConflictAction::KeepLocalUpload, &errored, false));
        assert!(!action_allowed(ConflictAction::UseCloudWithBackup, &errored, false));
        assert!(action_allowed(ConflictAction::Cancel, &errored, false));

        let empty = CloudReport::default();
        assert!(!action_allowed(ConflictAction::KeepLocalUpload, &empty, true));
        assert!(!action_allowed(ConflictAction::PlayWithoutSyncing, &empty, true));
        assert!(action_allowed(ConflictAction::Cancel, &empty, true));

        let owner = 76561198000000002;
        let dir = PathBuf::from("/home/deck/Game");
        let local_only_session =
            ReviewSession::open(owner, 440, dir.clone(), sample_local_only_report(), None, DriveLocation::Internal, 1);
        assert_eq!(local_only_session.actions(), vec![ConflictAction::Cancel, ConflictAction::KeepLocalUpload, ConflictAction::CheckAgain]);
        assert!(!local_only_session.can_apply(ConflictAction::UseCloudWithBackup));
        assert!(local_only_session.can_apply(ConflictAction::Cancel));

        let mixed_session =
            ReviewSession::open(owner, 440, dir.clone(), sample_report(false), None, DriveLocation::Internal, 1);
        assert_eq!(
            mixed_session.actions(),
            vec![ConflictAction::Cancel, ConflictAction::KeepLocalUpload, ConflictAction::UseCloudWithBackup,
                ConflictAction::CheckAgain]
        );
        assert!(mixed_session.can_apply(ConflictAction::UseCloudWithBackup));

        let mut modal = ReviewModal::default();
        modal.open_manual(owner, 440, dir, sample_report(true), DriveLocation::Internal, 1);
        modal.handle_press(Press::Move(Dir::Up), 2);
        assert_eq!(modal.focused(), Some(ConflictAction::UseCloudWithBackup));
        assert_eq!(modal.handle_press(Press::A, 2), None);
        modal
            .session
            .as_mut()
            .expect("open session")
            .report
            .errors
            .push(("x".into(), "failed".into()));

        // The stale action cannot apply; focus safely falls back to Cancel.
        assert_eq!(modal.handle_press(Press::A, 3), None);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        assert_eq!(modal.session.as_ref().unwrap().pending_source, None);
        assert_eq!(modal.handle_press(Press::A, 3), None, "invalidation frame cannot confirm");
        assert_eq!(modal.handle_press(Press::A, 4), Some(ConflictAction::Cancel));
    }

    #[test]
    fn w10_st03_stale_source_retires_on_pointer_and_navigation_without_rearming() {
        use ConflictAction::*;
        use ReviewControl::*;
        for pointer in [false, true] {
            let mut modal = inert_launch_review();
            let session = modal.session.as_mut().unwrap();
            assert_eq!(session.click_control(Action(UseCloudWithBackup), 11), None);
            assert_eq!(session.selected_source(), Some(UseCloudWithBackup));
            session.report.errors.push(("x".into(), "failed".into()));
            let action = if pointer {
                session.click_control(Continue, 12)
            } else {
                session.handle_press(Press::Move(Dir::Down), 12)
            };
            assert_eq!(action, None);
            assert_eq!(session.pending_source, None);
            assert_eq!(session.focused_control(), Action(Cancel));

            // Visibility/action availability returning does not resurrect the
            // staged consent. Only a new explicit source choice may stage.
            session.report.errors.clear();
            assert_eq!(session.click_control(Continue, 12), None);
            assert_eq!(session.click_control(Continue, 13), None);
            assert!(!session.control_enabled(Continue));
            assert_eq!(session.click_control(Action(KeepLocalUpload), 13), None);
            assert_eq!(session.selected_source(), Some(KeepLocalUpload));
            assert_eq!(session.click_control(Continue, 13), None);
            assert_eq!(session.click_control(Continue, 14), Some(KeepLocalUpload));
        }
    }

    #[test]
    fn revalidate_closes_on_offline_syncing_playing_launching_and_report_drift() {
        let owner = 76561198000000003;
        let dir = PathBuf::from("/home/deck/Game");
        let report = sample_report(true);
        let make = || {
            let mut modal = ReviewModal::default();
            modal.open_manual(
                owner,
                440,
                dir.clone(),
                report.clone(),
                DriveLocation::Internal,
                1,
            );
            assert!(modal.is_open());
            modal
        };

        let mut modal = make();
        modal.revalidate(50, owner + 1, true, |_| false, None, None, |_| Some(&report));
        assert!(!modal.is_open());

        let mut modal = make();
        modal.revalidate(50, 0, true, |_| false, None, None, |_| Some(&report));
        assert!(!modal.is_open());

        let mut modal = make();
        modal.revalidate(50, owner, false, |_| false, None, None, |_| Some(&report));
        assert!(!modal.is_open());

        let mut modal = make();
        modal.revalidate(50, owner, true, |id| id == 440, None, None, |_| Some(&report));
        assert!(!modal.is_open());

        let mut modal = make();
        modal.revalidate(50, owner, true, |_| false, Some(440), None, |_| Some(&report));
        assert!(!modal.is_open());

        let mut modal = make();
        modal.revalidate(50, owner, true, |_| false, None, Some(440), |_| Some(&report));
        assert!(!modal.is_open());

        let mut modal = make();
        modal.revalidate(50, owner, true, |_| false, None, None, |_| None);
        assert!(!modal.is_open());

        let newer = sample_report(true);
        let empty = CloudReport::default();
        let mut errored = sample_report(true);
        errored.errors.push(("a".into(), "failed".into()));
        for bad in [&newer, &empty, &errored] {
            let mut modal = make();
            modal.revalidate(50, owner, true, |_| false, None, None, |_| Some(bad));
            assert!(!modal.is_open());
        }

        // The unchanged receipt stays open.
        let mut modal = make();
        modal.revalidate(50, owner, true, |_| false, None, None, |_| Some(&report));
        assert!(modal.is_open());

        // Invalid reports never open a manual review.
        let mut invalid = ReviewModal::default();
        invalid.open_manual(0, 440, dir.clone(), report.clone(), DriveLocation::Internal, 1);
        assert!(!invalid.is_open());
        invalid.open_manual(owner, 441, dir.clone(), report.clone(), DriveLocation::Internal, 1);
        assert!(!invalid.is_open());
        invalid.open_manual(owner, 440, PathBuf::new(), report.clone(), DriveLocation::Internal, 1);
        assert!(!invalid.is_open());
        invalid.open_manual(owner, 440, dir.clone(), CloudReport::default(), DriveLocation::Internal, 1);
        assert!(!invalid.is_open());
        let mut no_receipt = sample_report(true);
        no_receipt.review = None;
        invalid.open_manual(owner, 440, dir.clone(), no_receipt, DriveLocation::Internal, 1);
        assert!(!invalid.is_open());
        invalid.open_manual(
            owner,
            440,
            dir.clone(),
            sample_report(true),
            DriveLocation::Internal,
            1,
        );
        assert!(invalid.is_open());
    }

    #[test]
    fn w177_launch_hold_requires_reviewable_conflict_and_never_opens_just_for_sync() {
        let mut modal = ReviewModal::default();
        let hold = |report| Some((440, PathBuf::from("fixture/game"), report,
            client::LaunchArgs::user(String::new()), DriveLocation::SdCard));
        modal.sync_launch_hold(1, None, 1);
        assert!(!modal.is_open());
        let mut clean = sample_report(true);
        clean.conflicts.clear();
        modal.sync_launch_hold(1, hold(clean), 2);
        assert!(!modal.is_open());
        let mut incomplete = sample_report(true);
        incomplete.review = None;
        modal.sync_launch_hold(1, hold(incomplete), 3);
        assert!(!modal.is_open());
        modal.sync_launch_hold(1, hold(sample_report(true)), 4);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        modal.sync_launch_hold(1, None, 5);
        assert!(!modal.is_open());
    }

    #[test]
    fn held_launch_loses_its_receipt_on_reconnect_or_new_account() {
        let report = sample_report(true);
        for (live, owner, changed) in [(false, 17, false), (true, 18, false), (true, 17, true)] {
            let mut modal = ReviewModal::default();
            modal.sync_launch_hold(17, Some((440, "fixture/game".into(), report.clone(),
                client::LaunchArgs::user(String::new()), DriveLocation::Internal)), 3);
            modal.handle_press(Press::Move(Dir::Right), 4);
            let latest = if changed { sample_report(true) } else { report.clone() };
            modal.revalidate(5, owner, live, |_| false, None, None, |_| Some(&latest));
            assert!(!modal.is_open(), "a stale held launch must not resurrect a prior choice");
        }
    }

    #[test]
    fn both_skins_wrap_full_localized_dates_without_hiding_a_digit() {
        for steam in [false, true] {
            for stamp in ["Wednesday, September 30, 2026, 11:59:59 PM", "2026年12月22日 星期二 23时59分59秒"] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let theme = ui::Theme::daylight();
                let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(240.0, 300.0));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(area), ..Default::default() }, |ui| {
                    let rows = layout_meta_rows(ui.painter(), &theme, 1.0, area.width(),
                        &[("Last modified", stamp.into()), ("Drive location", "Internal drive".into())]);
                    let card = Rect::from_min_size(area.min, vec2(area.width(), meta_card_height(1.0, &rows)));
                    paint_meta_card(ui.painter(), &theme, 1.0, steam, card, "", "Cloud", &rows, theme.accent);
                });
                textures.finish(&mut out);
                let shape = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.job.text == stamp => Some(t),
                    _ => None,
                }).unwrap();
                assert!(!shape.galley.elided);
                assert!(area.contains_rect(Rect::from_min_size(shape.pos, shape.galley.size())));
            }
        }
    }

    #[test]
    fn launch_hold_receipt_change_resets_focus_and_rejects_same_frame_confirm() {
        let owner = 76561198000000004;
        let dir = PathBuf::from("/run/media/sd0/SteamLibrary/steamapps/common/Game");
        let report = sample_report_with_space();
        let args = client::LaunchArgs::user(String::new());
        let mut modal = ReviewModal::default();
        modal.sync_launch_hold(
            owner,
            Some((440, dir.clone(), report.clone(), args.clone(), DriveLocation::SdCard)),
            10,
        );
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        modal.handle_press(Press::Move(Dir::Right), 11);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Same receipt preserves the focused action.
        modal.sync_launch_hold(
            owner,
            Some((440, dir.clone(), report.clone(), args.clone(), DriveLocation::SdCard)),
            12,
        );
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // A refreshed receipt reopens on Cancel and ignores a same-frame press.
        let newer = sample_report(true);
        modal.sync_launch_hold(
            owner,
            Some((440, dir.clone(), newer.clone(), args.clone(), DriveLocation::SdCard)),
            20,
        );
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        assert_eq!(modal.handle_press(Press::A, 20), None);
        assert_eq!(modal.handle_press(Press::B, 20), None);
        assert_eq!(modal.choose_frame_press(&[(Press::B, true)], 21, || {}), None);
        assert_eq!(modal.handle_press(Press::B, 22), Some(ConflictAction::Cancel));

        // Dropping the hold closes the modal.
        modal.sync_launch_hold(owner, None, 22);
        assert!(!modal.is_open());

        // Invalid reports never open.
        let mut invalid = sample_report(true);
        invalid.errors.push(("a".into(), "failed".into()));
        modal.sync_launch_hold(
            owner,
            Some((440, dir, invalid, args, DriveLocation::SdCard)),
            30,
        );
        assert!(!modal.is_open());
    }

    #[test]
    fn pointer_focus_cannot_land_on_destructive_action_before_arming() {
        let mut session = ReviewSession::open(
            76561198000000005,
            440,
            PathBuf::from("/home/deck/Game"),
            sample_report(true),
            None,
            DriveLocation::Internal,
            50,
        );
        let cloud = ReviewControl::Action(ConflictAction::UseCloudWithBackup);
        session.focus_control_pointer(cloud, false);
        assert_eq!(session.focused, ConflictAction::Cancel);
        session.focus_control_pointer(cloud, true);
        assert_eq!(session.focused, ConflictAction::UseCloudWithBackup);
        assert!(session.can_apply(ConflictAction::UseCloudWithBackup));
        assert_eq!(session.handle_press(Press::A, 50), None);
        assert_eq!(session.focused, ConflictAction::UseCloudWithBackup);
        assert_eq!(session.handle_press(Press::Move(Dir::Right), 51), None);
        assert_eq!(session.focused, ConflictAction::KeepLocalUpload);
    }

    #[test]
    fn drive_classification_handles_case_and_custom_mounts() {
        let root = Path::new("/home/deck/.local/share/Steam");
        assert_eq!(
            DriveLocation::classify(Path::new("/RUN/MEDIA/SD0/steamapps/common/Game"), root, None),
            DriveLocation::SdCard
        );
        assert_eq!(
            DriveLocation::classify(Path::new("/mnt/mmcblk0p1/steamapps/common/Game"), root, None),
            DriveLocation::SdCard
        );
        assert_eq!(
            DriveLocation::classify(Path::new("/mnt/external/steamapps/common/Game"), root, None),
            DriveLocation::SdCard
        );
        assert_eq!(
            DriveLocation::classify(Path::new("/mnt/data/steamapps/common/Game"), root, None),
            DriveLocation::Internal
        );
        assert_eq!(
            DriveLocation::classify(Path::new("/mnt/sdcard/steamapps/common/Game"), root, None),
            DriveLocation::SdCard
        );
    }

    #[test]
    fn clamp_visible_conflicts_prevents_file_list_from_overlapping_buttons() {
        // Plenty of vertical room: shows up to max_rows.
        assert_eq!(clamp_visible_conflicts(5, 4, 240.0, 34.0, 24.0, 12.0), (4, 1));
        // Tight height (e.g. 1.25x-1.35x scale with wrapped button row): shrinks shown count cleanly.
        assert_eq!(clamp_visible_conflicts(5, 4, 110.0, 34.0, 24.0, 12.0), (2, 3));
        assert_eq!(clamp_visible_conflicts(5, 4, 72.0, 34.0, 24.0, 12.0), (1, 4));
        // Zero/tiny budget: hides rows instead of overlapping bottom action buttons.
        assert_eq!(clamp_visible_conflicts(5, 4, 20.0, 34.0, 24.0, 12.0), (0, 5));
        assert_eq!(clamp_visible_conflicts(0, 4, 200.0, 34.0, 24.0, 12.0), (0, 0));
    }

    #[test]
    fn resolving_state_stays_open_during_sync_retries_on_error_and_closes_on_success() {
        let owner = 76561198000000001;
        let dir = PathBuf::from("/home/user/.local/share/Steam/steamapps/common/Game");
        let report = sample_report(true);
        let mut modal = ReviewModal::default();
        modal.open_manual(owner, 440, dir, report.clone(), DriveLocation::Internal, 1);
        modal.session.as_mut().unwrap().begin_resolving(ConflictAction::UseCloudWithBackup);

        // Stays open while sync is in flight.
        modal.revalidate(50, owner, true, |id| id == 440, None, None, |_| Some(&report));
        assert!(modal.is_open());
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // On RPC error, stays open with error message and Cancel default-focused, offering Retry.
        let mut errored = CloudReport { app_id: 440, ..Default::default() };
        errored.errors.push((String::new(), "Temporary network timeout".into()));
        modal.revalidate(50, owner, true, |_| false, None, None, |_| Some(&errored));
        assert!(modal.is_open());
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        let actions = modal.session.as_ref().unwrap().actions();
        assert_eq!(actions, vec![ConflictAction::Cancel, ConflictAction::CheckAgain]);

        // On concurrent refresh (`review_changed` with new receipt), resets to interactive diff with Cancel focused.
        let refreshed = sample_report(true);
        modal.revalidate(50, owner, true, |_| false, None, None, |_| Some(&refreshed));
        assert!(modal.is_open());
        assert!(modal.session.as_ref().unwrap().resolving.is_none());
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // On clean resolution (0 conflicts, 0 errors), closes automatically.
        modal.session.as_mut().unwrap().begin_resolving(ConflictAction::UseCloudWithBackup);
        let done = CloudReport { app_id: 440, downloaded: 1, ..Default::default() };
        modal.revalidate(50, owner, true, |_| false, None, None, |_| Some(&done));
        assert!(!modal.is_open());
    }

    #[test]
    fn duplicate_or_unverified_conflicts_cannot_trigger_a_cloud_restore() {
        let mut report = sample_report(false);
        report.conflicts.push(report.conflicts[0].clone());
        assert_eq!(cloud_restore_choice(&report), client::cloud::ConflictChoice::Cancel);
        assert!(!action_allowed(ConflictAction::KeepLocalUpload, &report, false));
        let mut report = sample_report(true);
        report.review = None;
        assert_eq!(cloud_restore_choice(&report), client::cloud::ConflictChoice::Cancel);
    }

    #[test]
    fn switching_an_armed_manual_target_cannot_replay_queued_confirm_presses() {
        use ConflictAction::*;
        let mut modal = ReviewModal::default();
        let report = sample_report(true);
        let dir = PathBuf::from("synthetic/game");
        modal.open_manual(17, 440, dir.clone(), report.clone(), DriveLocation::Internal, 10);
        modal.handle_press(Press::Move(Dir::Up), 11);
        modal.handle_press(Press::Move(Dir::Right), 11);
        assert_eq!(modal.focused(), Some(KeepLocalUpload));
        assert_eq!(modal.handle_press(Press::A, 11), None);
        // Same app, directory string and receipt, but different drive context.
        modal.open_manual(17, 440, dir.clone(), report.clone(), DriveLocation::SdCard, 12);
        let queued = [(Press::Move(Dir::Right), false), (Press::A, false), (Press::A, false)];
        assert_eq!(modal.choose_frame_press(&queued, 12, || {}), None);
        assert_eq!(modal.focused(), Some(Cancel));
        assert_eq!(modal.choose_frame_press(&queued[1..], 13, || {}), Some(Cancel));
        modal.handle_press(Press::Move(Dir::Right), 14);
        let incomplete = CloudReport { app_id: 441, ..Default::default() };
        modal.open_manual(23, 441, dir.clone(), incomplete, DriveLocation::Internal, 15);
        assert!(!modal.is_open());
        assert_eq!(modal.choose_frame_press(&queued, 16, || {}), None);

        modal.open_manual(17, 440, dir, report, DriveLocation::SdCard, 17);
        modal.session.as_mut().unwrap().begin_resolving(UseCloudWithBackup);
        modal.revalidate(18, 17, true, |_| false, None, None, |_| None);
        assert!(!modal.is_open());
        assert_eq!(modal.choose_frame_press(&queued, 19, || {}), None);
    }

    #[test]
    fn a_new_connection_or_failed_restore_never_inherits_overwrite_consent() {
        use ConflictAction::*;
        let original = sample_report(true);
        let current = sample_report_with_space(); // same app and bytes, new receipt with sufficient space
        let mut modal = ReviewModal::default();
        modal.open_manual(17, 440, "synthetic/game".into(), original.clone(), DriveLocation::Internal, 2);
        let s = modal.session.as_ref().unwrap();
        for action in [UseCloudWithBackup, KeepLocalUpload] {
            assert!(!s.admits_dispatch(action, 17, false, Some(&original)));
            assert!(!s.admits_dispatch(action, 23, true, Some(&original)));
            assert!(!s.admits_dispatch(action, 17, true, Some(&current)));
            assert!(!s.admits_dispatch(action, 17, true, None));
            assert!(s.admits_dispatch(action, 17, true, Some(&original)));
        }
        modal.session.as_mut().unwrap().begin_resolving(UseCloudWithBackup);
        let mut failed = CloudReport { app_id: 440, ..Default::default() };
        failed.errors.push(("synthetic".into(), "backup failed".into()));
        modal.revalidate(8, 17, true, |_| false, None, None, |_| Some(&failed));
        let s = modal.session.as_ref().unwrap();
        assert_eq!(s.focused, Cancel);
        assert_eq!(s.actions(), [Cancel, CheckAgain]);
        assert!(s.resolving.as_ref().unwrap().error.as_ref().is_some_and(|note| !note.contains("backup failed")));
        assert_eq!(modal.handle_press(Press::A, 8), None, "stale A on the error frame is not consent");
        let s = modal.session.as_ref().unwrap();
        assert!(!s.admits_dispatch(UseCloudWithBackup, 17, true, Some(&original)));
        assert!(!s.admits_dispatch(CheckAgain, 17, false, Some(&failed)));
        assert!(s.admits_dispatch(CheckAgain, 17, true, Some(&failed)));
        modal.revalidate(9, 17, true, |_| false, None, None, |_| Some(&current));
        assert_eq!(modal.focused(), Some(Cancel));
        modal.handle_press(Press::Move(Dir::Right), 9);
        assert_eq!(modal.focused(), Some(Cancel));
        assert_eq!(modal.handle_press(Press::A, 9), None);
        modal.handle_press(Press::Move(Dir::Up), 10);
        modal.handle_press(Press::Move(Dir::Right), 10);
        assert_eq!(modal.handle_press(Press::A, 10), None);
        modal.handle_press(Press::Move(Dir::Down), 11);
        assert_eq!(modal.handle_press(Press::A, 11), Some(KeepLocalUpload));
    }

    #[test]
    fn mixed_summary_binds_the_drive_and_requires_unambiguous_rollback_targets() {
        let game = Path::new("/home/test/library/steamapps/common/My SDCard Game");
        let root = Path::new("/home/test");
        assert_eq!(DriveLocation::classify(game, root, None), DriveLocation::Internal);
        assert_eq!(DriveLocation::classify(game, root, Some(Path::new("/run/media/test/card"))), DriveLocation::SdCard);
        let alias = Path::new("/media/sdcard/steamapps/common/G");
        assert_eq!(DriveLocation::classify(alias, root, Some(Path::new("/"))), DriveLocation::Internal);
        let r = sample_report(false);
        let summary = ConflictSummary::from_report(&r, DriveLocation::SdCard);
        assert_eq!((summary.local_file_count, summary.cloud_file_count, summary.drive), (2, 1, DriveLocation::SdCard));
        assert!(summary.can_use_cloud);
        assert_eq!(cloud_restore_choice(&r), client::cloud::ConflictChoice::PerFile {
            keep_cloud: vec!["saves/slot1.sav".into()], keep_local: vec!["profile.dat".into()],
        });
        for kind in 0..4 {
            let mut bad = sample_report(true);
            match kind {
                0 => bad.files.push(bad.files[0].clone()),
                1 => { let same_object = bad.files[0].raw.clone(); bad.files[1].raw = same_object; }
                2 => bad.files[0].raw.clear(),
                _ => bad.files[0].size += 1,
            }
            assert!(!ConflictSummary::from_report(&bad, DriveLocation::Internal).can_use_cloud);
            assert_eq!(cloud_restore_choice(&bad), client::cloud::ConflictChoice::Cancel);
            assert!(!action_allowed(ConflictAction::KeepLocalUpload, &bad, false));
        }
    }

    #[test]
    fn reconnect_requires_the_reviewed_rows_and_never_offers_steam_metadata() {
        let report = sample_report(true);
        let mut modal = ReviewModal::default();
        modal.open_manual(17, 440, "synthetic/game".into(), report.clone(), DriveLocation::SdCard, 5);
        let s = modal.session.as_ref().unwrap();
        assert_eq!(s.focused, ConflictAction::Cancel);
        let mut changed = report.clone(); // same Arc, different on-disk observation
        changed.conflicts[0].local_size += 1;
        assert!(!s.admits_dispatch(ConflictAction::UseCloudWithBackup, 17, true, Some(&changed)));
        for name in ["remotecache.vdf", r"saves\RemoteCache.VDF", "%WinAppDataLocal%remotecache.vdf",
                     "save/../slot", "save/file.sircloud", "saves/slot."] {
            let mut bad = report.clone();
            bad.files[0].raw = name.into();
            assert_eq!(cloud_restore_choice(&bad), client::cloud::ConflictChoice::Cancel);
            bad.conflicts[0].name = name.into();
            bad.files.clear();
            assert!(!action_allowed(ConflictAction::KeepLocalUpload, &bad, false));
        }
        let mut aliased = report.clone();
        aliased.conflicts[1].name = r"SAVES\slot1.sav".into();
        assert!(!report_ready(&aliased));
        modal.revalidate(6, 17, false, |_| false, None, None, |_| Some(&report));
        assert!(!modal.is_open());
        modal.open_manual(17, 440, "synthetic/game".into(), changed, DriveLocation::SdCard, 7);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        assert_eq!(modal.handle_press(Press::A, 7), None);
    }

    #[test]
    fn mixed_remote_and_local_only_partitions_cloud_restore_choice() {
        let local_only = sample_local_only_report();
        assert_eq!(cloud_restore_choice(&local_only), client::cloud::ConflictChoice::Cancel);

        let mixed = sample_report(false);
        assert_eq!(
            cloud_restore_choice(&mixed),
            client::cloud::ConflictChoice::PerFile {
                keep_local: vec!["profile.dat".into()],
                keep_cloud: vec!["saves/slot1.sav".into()],
            }
        );

        let all_remote = sample_report(true);
        assert_eq!(
            cloud_restore_choice(&all_remote),
            client::cloud::ConflictChoice::PerFile {
                keep_local: Vec::new(),
                keep_cloud: vec!["saves/slot1.sav".into(), "profile.dat".into()],
            }
        );
    }

    #[test]
    fn steam_modal_shell_preserves_cancel_first_and_light_theme_contrast() {
        use crate::bigpicture::steam_skin::wcag_contrast_ratio;
        use crate::bigpicture::steam_skin_modals::{SteamModalPalette, steam_surface_theme};

        let mut modal = ReviewModal::default();
        modal.open_manual(
            76561198000000001,
            440,
            PathBuf::from("/home/user/.local/share/Steam/steamapps/common/TF2"),
            sample_report(true),
            DriveLocation::Internal,
            1,
        );
        let session = modal.session.as_ref().expect("conflict modal must open");
        assert_eq!(session.focused, ConflictAction::Cancel, "Cancel must always be default-focused");

        // SteamGameMode surface theme from Light AuroraDefault meets WCAG AA on modal card.
        let light = ui::Theme::daylight();
        let steam_t = steam_surface_theme(&light);
        let pal = SteamModalPalette::steam_deck();
        assert!(!light.dark, "AuroraDefault Light theme must remain untouched");
        assert!(wcag_contrast_ratio(steam_t.text, pal.card_surface) >= 7.0);
        assert!(wcag_contrast_ratio(steam_t.text_dim, pal.card_surface) >= 4.5);
        assert!(wcag_contrast_ratio(pal.button_focused_text, pal.button_focused_fill) >= 15.0);
        assert!(wcag_contrast_ratio(pal.button_focused_text, pal.accent_blue) >= 4.5);
    }
    #[test]
    fn w38_retired_review_reserves_only_the_retirement_input_frame() {
        let mut modal = inert_launch_review();
        assert!(modal.begin_sync(11));
        modal.close();
        modal.finish_sync(true, 11);
        assert!(modal.is_open(), "parent still routes this input batch to the retired modal");
        assert!(modal.session.is_none());
        assert_eq!(modal.choose_frame_press(&[(Press::A, false), (Press::B, false)], 11, || {}), None);
        assert!(!modal.begin_sync(11), "another layout pass must not restore a card");
        assert!(modal.is_open(), "keep the input fence through all passes of the frame");
        assert!(!modal.begin_sync(12));
        assert!(!modal.is_open(), "restore normal page input on the next frame");
    }

    #[test]
    fn w38_held_back_requires_current_report_and_turn_after_reopen() {
        use client::{LaunchOutcome, LaunchPhase, LaunchScope};
        let old = sample_report(true);
        let fresh = sample_report(true);
        let first = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: LaunchPhase::Cloud };
        let second = LaunchScope { turn: 12, ..first };
        let mut state = client::State::default();
        state.steam_id = first.owner;
        state.account = "fixture".into();
        state.launch_epoch = first.login_epoch;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_scope = Some(first);
        state.launch_outcome = Some(LaunchOutcome::HeldCloudReview);
        state.cloud.insert(first.app_id, old.clone());
        state.cloud_review_origins.insert(first.app_id, (old.review.clone().unwrap(), Some(first)));
        let args = client::LaunchArgs::user(String::new());
        let mut prior = ReviewSession::open(first.owner, first.app_id, "fixture/game".into(),
            old, Some(args.clone()), DriveLocation::Internal, 10);
        prior.origin = Some(first);
        prior.login_epoch = first.login_epoch;
        assert_eq!(prior.held_cancel_scope(&state), Some(first));
        prior.hold_cancel_rejected = true;
        let removed = state.cloud.remove(&first.app_id).unwrap();
        assert!(prior.displaced_by_held_review(&state), "a removed rejected offer cannot keep owning input");
        state.cloud.insert(first.app_id, removed);
        assert!(!prior.displaced_by_held_review(&state), "keep the visible rejection for the exact offer");
        prior.hold_cancel_rejected = false;

        state.cloud.insert(first.app_id, fresh.clone());
        state.cloud_review_origins.insert(first.app_id, (fresh.review.clone().unwrap(), Some(first)));
        assert_eq!(prior.held_cancel_scope(&state), None, "an AppID/scope match alone is not the reviewed report");
        assert!(!prior.displaced_by_held_review(&state));
        prior.hold_cancel_rejected = true;
        assert!(prior.displaced_by_held_review(&state));
        prior.hold_cancel = Some(std::time::Instant::now());
        assert!(!prior.displaced_by_held_review(&state), "same-turn cancel receipt remains authoritative");

        state.launch_scope = Some(second);
        state.cloud_review_origins.insert(second.app_id, (fresh.review.clone().unwrap(), Some(second)));
        assert!(prior.displaced_by_held_review(&state));
        assert_eq!(prior.held_cancel_scope(&state), None);
        let mut next = ReviewSession::open(second.owner, second.app_id, "fixture/game".into(),
            fresh, Some(args), DriveLocation::Internal, 20);
        next.origin = Some(second);
        next.login_epoch = second.login_epoch;
        assert_eq!(next.held_cancel_scope(&state), Some(second));
        assert_eq!(next.choose_presented_frame_press(&[(Press::B, false), (Press::A, false)],
            20, true, None, || {}), None);
        assert_eq!(next.choose_presented_frame_press(&[(Press::B, true), (Press::A, false)],
            21, true, None, || {}), None);
        assert_eq!(next.choose_presented_frame_press(&[(Press::B, false), (Press::A, false)],
            22, false, None, || {}), Some(ConflictAction::Cancel));
        state.launch_epoch += 1;
        assert_eq!(next.held_cancel_scope(&state), None, "same account re-login invalidates consent");
    }

    #[test]
    fn w13_new_conflict_waits_for_old_exact_terminal_and_cannot_bypass() {
        use client::{CloudChoiceStatus as S, CloudChoiceTicket, LaunchScope, LaunchPhase, LaunchOutcome};
        let old = sample_report(true);
        let fresh = sample_report(true);
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: LaunchPhase::Cloud };
        let ticket = CloudChoiceTicket::prepare(7, 9, Some(scope), &old).unwrap();
        let mut watch = ChoiceWatch::new(ticket.clone());
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_scope = Some(scope);
        state.launch_outcome = Some(LaunchOutcome::HeldCloudReview);
        state.cloud.insert(440, fresh.clone());
        state.cloud_review_origins.insert(440, (fresh.review.clone().unwrap(), Some(scope)));
        assert!(replacement_for_terminal_choice(&state, &old, scope, &watch).is_none());
        state.cloud_choice_receipts.insert(ticket.request_id(), (ticket, S::Failed("fixture".into())));
        watch.observe(&state);
        assert!(replacement_for_terminal_choice(&state, &old, scope, &watch)
            .is_some_and(|(origin, rep)| origin == scope && same_live_report(rep, &fresh)));
        assert!(replacement_for_terminal_choice(&state, &old, LaunchScope { turn: 12, ..scope }, &watch).is_none());
        let session = ReviewSession::open(7, 440, PathBuf::from("fixture"), fresh,
            Some(client::LaunchArgs::user(String::new())), DriveLocation::Internal, 1);
        assert!(session.footer_controls().contains(&ReviewControl::Action(ConflictAction::PlayWithoutSyncing)));
        assert!(!session.can_apply(ConflictAction::PlayWithoutSyncing));
        let mut session=session;session.login_epoch=9;session.origin=Some(scope);
        assert!(session.can_apply(ConflictAction::PlayWithoutSyncing));
        session.login_epoch=10;assert!(!session.can_apply(ConflictAction::PlayWithoutSyncing));
    }

    #[test]
    fn w12_cloud_ticket_late_same_app_completion_does_not_finish_new_choice() {
        use client::{CloudChoiceStatus as S, CloudChoiceTicket, LaunchScope, LaunchPhase};
        let report = sample_report(true);
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: LaunchPhase::Cloud };
        let ticket = CloudChoiceTicket::prepare(7, 9, Some(scope), &report).unwrap();
        let reopened = CloudChoiceTicket::prepare(7, 9, Some(LaunchScope { turn: 12, ..scope }), &sample_report(true)).unwrap();
        let mut watch = ChoiceWatch::new(reopened.clone());
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        // Deliberately reuse the new request key with the wrong capability.
        state.cloud_choice_receipts.insert(reopened.request_id(), (ticket, S::Completed { continued_launch: true }));
        watch.observe(&state);
        assert!(!watch.finished());
        assert!(watch.can_cancel());
        state.cloud_choice_receipts.insert(reopened.request_id(), (reopened.clone(), S::Accepted { scope: Some(LaunchScope { turn: 13, ..scope }) }));
        watch.observe(&state);
        assert!(!watch.finished());
        watch.requested_cancel(true);
        assert!(!watch.can_cancel());
        assert!(!watch.finished());
        state.cloud_choice_receipts.insert(reopened.request_id(), (reopened.clone(), S::CancelRejected("fixture".into())));
        watch.observe(&state);
        assert!(watch.close_only() && !watch.can_cancel());
        assert!(!watch.failed() && !watch.finished());
        assert!(watch.close_or_request_cancel(|_| panic!("rejected ticket must not be cancelled twice")));
        state.cloud_choice_receipts.insert(reopened.request_id(), (reopened.clone(), S::Irrevocable));
        watch.observe(&state);
        assert!(watch.close_only() && !watch.can_cancel() && !watch.finished());
        state.cloud_choice_receipts.insert(reopened.request_id(), (reopened, S::Completed { continued_launch: false }));
        watch.observe(&state);
        assert!(watch.finished());
    }

    #[test]
    fn m29h_double_cancel_rejection_keeps_safe_back() {
        use client::{CloudChoiceStatus as S, CloudChoiceTicket, Event, LaunchOutcome, LaunchPhase, LaunchScope};
        let origin = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: LaunchPhase::Cloud };
        let next = LaunchScope { turn: 12, ..origin };
        let report = sample_report(true);
        let ticket = CloudChoiceTicket::prepare(7, 9, Some(origin), &report).unwrap();
        let other = CloudChoiceTicket::prepare(7, 9, Some(next), &sample_report(true)).unwrap();
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Link(client::Link::Online));
        let receipt = |status| Event::CloudChoiceReceipt { ticket: ticket.clone(), status };
        let mut session = ReviewSession::open(7, 440, "fixture/game".into(), report,
            Some(client::LaunchArgs::user(String::new())), DriveLocation::Internal, 10);
        session.origin = Some(origin);
        session.login_epoch = 9;
        session.watch = Some(ChoiceWatch::new(ticket.clone()));
        let back = |s: &mut ReviewSession, frame| s.choose_presented_frame_press(
            &[(Press::B, false)], frame, true, None, || {});
        let mut sends = 0;
        assert_eq!(back(&mut session, 11), Some(ConflictAction::Cancel));
        assert!(!session.watch.as_mut().unwrap().close_or_request_cancel(|t| {
            assert_eq!(t, &ticket); sends += 1; true
        }));
        assert_eq!(back(&mut session, 12), None, "still waiting for admission of cancellation");
        let stale_pending = session.watch.clone().unwrap();

        // A refusal observed in the other UI first must survive both a newer
        // genuine acceptance and an old in-flight clone on mode switch.
        let mut shared = stale_pending.clone();
        let rejected = || receipt(S::CancelRejected("same reason".into()));
        state.apply(&rejected());
        shared.observe(&state);
        let local = session.watch.as_mut().unwrap();
        assert!(local.sync_cancel_from(&shared));
        assert!(!local.sync_cancel_from(&stale_pending));
        state.apply(&Event::LaunchScoped { scope: next, outcome: LaunchOutcome::Begun });
        state.apply(&receipt(S::Accepted { scope: Some(next) }));
        local.observe(&state);
        assert!(local.admitted() && local.close_only() && !local.can_cancel() && !local.terminal());
        for _ in 0..2 {
            state.apply(&rejected());
            local.observe(&state);
            assert!(local.close_only() && !local.can_cancel() && !local.terminal());
            assert_eq!(local.cancel_label(), t!("Close, continue in background"));
            assert_eq!(local.note(), t!("Cancellation was rejected. Waiting for the operation result."));
        }

        session.reset_controls(13); // fresh Back after the receipt changed the footer
        assert_eq!(back(&mut session, 13), None);
        assert_eq!(back(&mut session, 14), Some(ConflictAction::Cancel));
        assert!(!session.can_apply(ConflictAction::KeepLocalUpload));
        assert!(!session.can_apply(ConflictAction::UseCloudWithBackup));
        let local = session.watch.as_mut().unwrap();
        assert!(local.close_or_request_cancel(|_| { sends += 1; true }));
        assert_eq!(sends, 1, "closing is local; no second cancel command");
        local.dismiss_presentation();
        assert!(local.is_backgrounded() && !local.terminal());
        let mut fresh = ChoiceWatch::new(other);
        assert!(!fresh.sync_cancel_from(local), "same AppID is not the same ticket");
        state.apply(&receipt(S::Irrevocable));
        local.observe(&state);
        assert!(local.is_backgrounded() && !local.finished());
        state.apply(&receipt(S::Completed { continued_launch: false }));
        local.observe(&state);
        fresh.observe(&state);
        assert!(local.finished() && local.is_backgrounded());
        assert!(fresh.can_cancel() && !fresh.terminal() && !fresh.is_backgrounded());
    }

    #[test]
    fn w33_held_watch_accepts_only_exact_bound_new_cloud_turn_and_keeps_cancel() {
        use client::{CloudChoiceStatus as S, CloudChoiceTicket, LaunchScope, LaunchPhase, LaunchOutcome as O};
        let report=sample_report(true);
        let origin=LaunchScope{owner:7,login_epoch:9,app_id:440,turn:11,phase:LaunchPhase::Cloud};
        let next=LaunchScope{turn:17,..origin};
        let ticket=CloudChoiceTicket::prepare(7,9,Some(origin),&report).unwrap();
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.apply(&client::Event::LaunchScoped{scope:origin,outcome:O::Begun});
        state.apply(&client::Event::LaunchScoped{scope:origin,outcome:O::HeldCloudReview});
        let mut watch=ChoiceWatch::new(ticket.clone());
        state.apply(&client::Event::CloudChoiceReceipt{ticket:ticket.clone(),status:S::Accepted{scope:Some(next)}});
        watch.observe(&state);
        assert!(!watch.admitted() && watch.can_cancel());
        state.apply(&client::Event::LaunchScoped{scope:next,outcome:O::Begun});
        watch.observe(&state);
        assert!(watch.admitted() && watch.can_cancel() && !watch.finished());
        assert!(watch.admitted_for(origin,&report));
        let unrelated=LaunchScope{turn:21,..origin};
        state.apply(&client::Event::LaunchScoped{scope:unrelated,outcome:O::Begun});
        let mut late=ChoiceWatch::new(ticket);
        late.observe(&state);
        assert!(!late.admitted() && late.can_cancel());
    }

    #[test]
    fn w14_cloud_bypass_only_same_ticket_admission_retires_holder() {
        use client::{CloudChoiceStatus as S, CloudChoiceTicket, Event, LaunchOutcome as O, LaunchScope, LaunchPhase};
        let report = sample_report(true);
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: LaunchPhase::Cloud };
        let ready = || {
            let mut state = client::State::default();
            state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
            state.apply(&Event::Link(client::Link::Online));
            state.apply(&Event::LaunchScoped { scope, outcome: O::Begun });
            state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 9, app_id: 440,
                report: report.review.clone().unwrap(), origin: Some(scope) });
            state.apply(&Event::CloudReport { report: report.clone(),
                held_launch: Some(client::LaunchArgs::user(String::new())) });
            state.apply(&Event::LaunchScoped { scope, outcome: O::HeldCloudReview });
            assert_eq!(verified_origin(&state, &report), Some(Some(scope)));
            assert_eq!(state.launch_outcome, Some(O::HeldCloudReview));
            state
        };
        let ticket = CloudChoiceTicket::prepare(7, 9, Some(scope), &report).unwrap();
        let other = CloudChoiceTicket::prepare(7, 9, Some(scope), &report).unwrap();

        // Keep the original wrong-capability collision as an adversarial
        // negative, but never use this unbound map to grant admission.
        let mut unbound = ready();
        let mut watch = ChoiceWatch::new_bypass(ticket.clone());
        unbound.cloud_choice_receipts.insert(ticket.request_id(), (other.clone(), S::Completed { continued_launch: true }));
        watch.observe(&unbound);
        assert!(!watch.admitted());
        unbound.cloud_choice_receipts.insert(ticket.request_id(), (ticket.clone(), S::Accepted { scope: Some(scope) }));
        watch.observe(&unbound);
        assert!(!watch.admitted(), "receipt map alone is not an actor admission");

        let mut state = ready();
        let successor = LaunchScope { turn: 12, ..scope };
        state.apply(&Event::CloudChoiceReceipt { ticket: other, status: S::Completed { continued_launch: true } });
        watch.observe(&state);
        assert!(!watch.admitted());
        state.apply(&Event::CloudChoiceReceipt { ticket: ticket.clone(), status: S::Accepted { scope: Some(successor) } });
        watch.observe(&state);
        assert!(!watch.admitted(), "bypass must keep the original turn");
        state.apply(&Event::CloudChoiceReceipt { ticket: ticket.clone(), status: S::Rejected("fixture".into()) });
        watch.observe(&state);
        assert!(watch.failed() && !watch.admitted());
        // A rejected ticket cannot be resurrected by a later Accepted event.
        state.apply(&Event::CloudChoiceReceipt { ticket: ticket.clone(), status: S::Accepted { scope: Some(scope) } });
        let mut rejected_again = ChoiceWatch::new_bypass(ticket.clone());
        rejected_again.observe(&state);
        assert!(rejected_again.failed() && !rejected_again.admitted());

        // A new request on the still-held exact review gets a fresh ticket.
        // The actor emits Accepted for this original scope before its later
        // terminal receipt; admission is not proof of GameStarted.
        assert_eq!(verified_origin(&state, &report), Some(Some(scope)));
        let fresh = CloudChoiceTicket::prepare(7, 9, Some(scope), &report).unwrap();
        assert_ne!(fresh, ticket);
        let mut accepted = ChoiceWatch::new_bypass(fresh.clone());
        state.apply(&Event::CloudChoiceReceipt { ticket: fresh.clone(), status: S::Accepted { scope: Some(scope) } });
        accepted.observe(&state);
        assert!(accepted.bypass_admitted() && !accepted.finished());
        assert!(accepted.admitted_for(scope, &report));
        assert!(!accepted.admitted_for(scope, &sample_report(true)));

        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        state.apply(&Event::CloudChoiceReceipt { ticket: fresh, status: S::Completed { continued_launch: true } });
        accepted.observe(&state);
        assert!(!accepted.finished() && !accepted.current(&state));
        assert!(state.cloud_choice_receipts.is_empty());
    }
    #[test]
    fn m33c_cloud_accepted_successor_refresh_waits_for_both_hold_and_terminal() {
        use client::{CloudChoiceStatus as S, CloudChoiceTicket, Event, LaunchOutcome as O, LaunchPhase, LaunchScope};
        use ConflictAction::{Cancel, KeepLocalUpload};
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: LaunchPhase::Cloud };
        let next = LaunchScope { turn: 12, ..scope };
        let old = sample_report(true);
        let mut report = old.clone();
        report.review = Some(Arc::new(()));
        report.review_changed = true;
        let args = client::LaunchArgs::user(String::new());

        for terminal_first in [false, true] {
            for exact in [false, true] {
                let mut state = client::State::default();
                state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
                state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
                state.apply(&Event::Link(client::Link::Online));
                state.apply(&Event::LaunchScoped { scope, outcome: O::Begun });
                state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 9, app_id: 440,
                    report: old.review.clone().unwrap(), origin: Some(scope) });
                state.apply(&Event::CloudReport { report: old.clone(), held_launch: Some(args.clone()) });
                state.apply(&Event::LaunchScoped { scope, outcome: O::HeldCloudReview });

                let ticket = CloudChoiceTicket::prepare(7, 9, Some(scope), &old).unwrap();
                let admitted = if exact { ticket.clone() } else {
                    CloudChoiceTicket::prepare(7, 9, Some(scope), &old).unwrap()
                };
                let mut session = ReviewSession::open(7, 440, "fixture/game".into(), old.clone(),
                    Some(args.clone()), DriveLocation::Internal, 11);
                session.login_epoch = 9;
                session.origin = Some(scope);
                session.begin_resolving(KeepLocalUpload);
                session.watch = Some(ChoiceWatch::new(ticket.clone()));
                let failed = Event::CloudChoiceReceipt { ticket, status: S::Failed("synthetic".into()) };
                let held = Event::LaunchScoped { scope: next, outcome: O::HeldCloudReview };
                state.apply(&Event::LaunchScoped { scope: next, outcome: O::Begun });
                state.apply(&Event::CloudChoiceReceipt { ticket: admitted, status: S::Accepted { scope: Some(next) } });
                state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 9, app_id: 440,
                    report: report.review.clone().unwrap(), origin: Some(next) });
                state.apply(&Event::CloudReport { report: report.clone(), held_launch: Some(args.clone()) });
                state.apply(if terminal_first { &failed } else { &held });
                let watch = session.watch.as_mut().unwrap();
                watch.observe(&state);
                assert!(replacement_for_terminal_choice(&state, &old, scope, watch).is_none());
                state.apply(if terminal_first { &held } else { &failed });
                assert_eq!(session.displaced_by_held_review(&state), !exact);
                let watch = session.watch.as_mut().unwrap();
                watch.observe(&state);
                let refreshed = replacement_for_terminal_choice(&state, &old, scope, watch);
                if !exact {
                    assert!(refreshed.is_none(), "same app, token and turn are not an admitted ticket");
                    continue;
                }
                let (accepted, refreshed) = refreshed.unwrap();
                session.replace_choice_report(Some(accepted), refreshed.clone(), 20);
                assert_eq!(session.origin, Some(next));
                assert!(session.watch.is_none() && session.resolving.is_none());
                assert_eq!(session.selected_source(), None);
                assert_eq!(session.focused_control(), ReviewControl::Action(Cancel));
                assert!(!session.armed(20));
                assert!(session.armed(21));
                assert!(same_live_report(&session.report, &report));
                // There is no proof of which row's contents changed.
                assert!(session.reading.changed.is_empty());
                assert_eq!(session.reading.reveal.as_ref(), Some(&report.conflicts[0].name));
            }
        }
    }

    #[test]
    fn m33c_legacy_cloud_check_finishes_only_a_new_paired_clean_or_error_read() {
        use client::{Event, Link};
        use ConflictAction::{Cancel, CheckAgain, KeepLocalUpload};
        let report = sample_report(true);
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::CloudSyncing { app_id: 440 });
        state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 9, app_id: 440,
            report: report.review.clone().unwrap(), origin: None });
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        assert!(state.cloud_readout_stamp(440).is_some());
        let mut session = ReviewSession::open(7, 440, "fixture/game".into(), report,
            None, DriveLocation::Internal, 10);
        session.login_epoch = 9;
        let now = std::time::Instant::now();
        let terminal = |errors| Event::CloudReport {
            report: CloudReport { app_id: 440, finished: 20, errors, ..Default::default() },
            held_launch: None,
        };

        session.start_legacy_manual_check(&state, now, 11);
        state.apply(&terminal(Vec::new())); // Not paired with a new read.
        assert!(!session.finish_legacy_manual_check(&state, now, 12));
        assert!(session.legacy_manual_check.is_some());

        state.apply(&Event::CloudSyncing { app_id: 440 });
        assert!(!session.finish_legacy_manual_check(&state, now, 13));
        state.apply(&terminal(vec![("private-path".into(), "network".into())]));
        assert!(!session.finish_legacy_manual_check(&state, now, 14));
        assert!(session.legacy_manual_check.is_none());
        let error = session.resolving.as_ref().unwrap().error.as_deref().unwrap();
        assert!(!error.contains("private-path"));
        assert_eq!(session.focused_control(), ReviewControl::Action(Cancel));
        assert_eq!(session.actions(), [Cancel, CheckAgain]);
        assert!(!session.can_apply(KeepLocalUpload));
        assert!(!session.armed(14));

        session.start_legacy_manual_check(&state, now, 15);
        state.apply(&Event::CloudSyncing { app_id: 440 });
        state.apply(&terminal(Vec::new()));
        assert!(session.finish_legacy_manual_check(&state, now, 16));
        assert!(session.legacy_manual_check.is_none());
    }

    #[test]
    fn m33c_equal_file_metadata_discloses_real_content_conflict() {
        let mut report = sample_report(true);
        report.conflicts[0].local_size = report.conflicts[0].cloud_size;
        report.conflicts[0].local_time = report.conflicts[0].cloud_time;
        let c = &report.conflicts[0];
        let remote = &report.files[0];
        assert!(equal_metadata_conflict_note(c, Some(remote)).is_some());
        assert!(equal_metadata_conflict_note(c, None).is_none());
        assert!(equal_metadata_conflict_note(c, Some(&CloudFile {
            size_reported: false, ..remote.clone()
        })).is_none());
        assert!(equal_metadata_conflict_note(c, Some(&CloudFile {
            time: remote.time + 1, ..remote.clone()
        })).is_none());

        let unreported = CloudFile { size_reported: false, ..remote.clone() };
        let later = CloudFile { time: remote.time + 1, ..remote.clone() };
        let wrong_size = CloudFile { size: remote.size + 1, ..remote.clone() };
        assert!(equal_metadata_conflict_note(c, Some(&wrong_size)).is_none());

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let note = equal_metadata_conflict_note(c, Some(remote)).unwrap();
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(460.0, 400.0));
                for scale in [1.0_f32, 1.42] {
                    // A later exact proof may restore the caption; repeated
                    // legacy/stale snapshots never keep the previous note.
                    for (shown, present) in [(Some(remote), true), (None, false), (Some(&unreported), false),
                        (Some(&later), false), (Some(&wrong_size), false), (Some(remote), true)] {
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                            paint_conflict_file(ui, c, shown, false, scale,
                                Color32::WHITE, Color32::GRAY, Color32::BLUE);
                        });
                        textures.finish(&mut out);
                        let seen = out.shapes.iter().any(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.job.text.as_str() == note => {
                                !text.galley.elided
                                    && shape.clip_rect.contains_rect(Rect::from_min_size(text.pos, text.galley.size()))
                            }
                            _ => false,
                        });
                        assert_eq!(seen, present, "equal metadata note must be readable only with both copies");
                        for label in [t!("Cloud saves"), t!("Local saves")] {
                            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                                egui::Shape::Text(text) if text.galley.job.text.as_str() == label)),
                                "lack of equality proof must not hide either conflict version");
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w53_conflict_metadata_equality_requires_reported_size_without_changing_source_admission() {
        use ConflictAction::*;
        let mut known = sample_report(true);
        known.conflicts[0].local_size = known.conflicts[0].cloud_size;
        known.conflicts[0].local_time = known.conflicts[0].cloud_time;
        assert!(report_ready(&known));
        assert!(equal_metadata_conflict_note(&known.conflicts[0], known.files.first()).is_some());

        let mut legacy = known.clone();
        legacy.files[0].size_reported = false;
        assert_eq!(legacy.files[0].size_for_display(), Some(known.conflicts[0].cloud_size));
        assert_eq!(legacy.files[0].reported_size(), None);
        assert!(equal_metadata_conflict_note(&legacy.conflicts[0], legacy.files.first()).is_none());
        // Source decisions are still independently governed by the exact
        // review; lack of the equality note neither chooses nor disables one.
        for held_launch in [false, true] {
            for action in [Cancel, KeepLocalUpload, UseCloudWithBackup, PlayWithoutSyncing, CheckAgain] {
                assert_eq!(action_allowed(action, &legacy, held_launch),
                    action_allowed(action, &known, held_launch));
            }
        }
        let known_summary = ConflictSummary::from_report(&known, DriveLocation::Internal);
        let legacy_summary = ConflictSummary::from_report(&legacy, DriveLocation::Internal);
        assert_eq!(legacy_summary.local_file_count, known_summary.local_file_count);
        assert_eq!(legacy_summary.cloud_file_count, known_summary.cloud_file_count);
        assert_eq!(legacy_summary.can_use_cloud, known_summary.can_use_cloud);
        assert!(!legacy_summary.cloud_size_exact && known_summary.cloud_size_exact);
        assert!(!same_live_report(&known, &legacy), "size presence is a different report even with the same token");
        assert!(!same_live_report(&legacy, &known), "a later positive proof cannot revive an old review");
        assert!(same_live_report(&known, &known));
        assert!(same_live_report(&legacy, &legacy));

        // Explicit zero is still numeric metadata. A default zero from an
        // unreported object is not proof, even alongside the same timestamp.
        let mut zero = known.conflicts[0].clone();
        zero.local_size = 0;
        zero.cloud_size = 0;
        let mut zero_remote = CloudFile { size: 0, ..known.files[0].clone() };
        assert!(equal_metadata_conflict_note(&zero, Some(&zero_remote)).is_some());
        zero_remote.size_reported = false;
        assert!(equal_metadata_conflict_note(&zero, Some(&zero_remote)).is_none());
        zero_remote.size_reported = true;
        zero.local_time = 0;
        zero.cloud_time = 0;
        zero_remote.time = 0;
        assert!(equal_metadata_conflict_note(&zero, Some(&zero_remote)).is_none(), "unreported timestamps cannot match");
    }

    #[test]
    fn w14_manual_watch_replaces_only_its_own_fresh_conflict_after_terminal(){
        use client::{CloudChoiceStatus as S,CloudChoiceTicket};
        let old=sample_report(true);let fresh=sample_report(true);
        let ticket=CloudChoiceTicket::prepare(7,9,None,&old).unwrap();
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.cloud.insert(old.app_id,fresh.clone());state.cloud_review_origins.insert(old.app_id,(fresh.review.clone().unwrap(),None));
        let mut watch=ChoiceWatch::new(ticket.clone());
        assert!(replacement_for_choice(&state,&old,None,&watch).is_none());
        state.cloud_choice_receipts.insert(ticket.request_id(),(ticket.clone(),S::Failed("fixture".into())));
        watch.observe(&state);assert!(replacement_for_choice(&state,&old,None,&watch).is_some());
        state.cloud_choice_receipts.insert(ticket.request_id(),(ticket,S::Completed{continued_launch:false}));
        watch.observe(&state);assert!(watch.failed()); // no regression after terminal
        assert!(choice_terminal_notice(&S::Irrevocable).is_none());
        assert!(choice_terminal_notice(&S::Completed{continued_launch:true}).is_some());
    }
    #[test]
    fn w12_cloud_backup_failure_is_not_request_rejection_or_cancel_success() {
        use client::{CloudChoiceStatus as S, CloudChoiceTicket};
        let report = sample_report(true);
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        let ticket = CloudChoiceTicket::prepare(7, 9, None, &report).unwrap();
        let mut watch = ChoiceWatch::new(ticket.clone());
        watch.requested_cancel(false);
        assert!(watch.can_cancel() && !watch.finished());
        assert!(!watch.failed());
        state.cloud_choice_receipts.insert(ticket.request_id(), (ticket.clone(), S::Failed("synthetic backup failure".into())));
        watch.observe(&state);
        assert!(watch.failed() && watch.close_only() && !watch.finished());
        let failure = watch.note();
        let rejected = CloudChoiceTicket::prepare(7, 9, None, &sample_report(true)).unwrap();
        let mut second = ChoiceWatch::new(rejected.clone());
        state.cloud_choice_receipts.insert(rejected.request_id(), (rejected, S::Rejected("synthetic stale review".into())));
        second.observe(&state);
        assert!(second.failed() && !second.finished());
        assert_ne!(failure, second.note());
        assert!(!second.note().contains("synthetic"));
    }

    #[test]
    fn w12_move_and_continue_same_frame_never_submits() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut modal = inert_launch_review();
        let session = modal.session.as_mut().unwrap();
        assert_eq!(session.click_control(Action(KeepLocalUpload), 11), None);
        assert_eq!(modal.choose_frame_press(&[(Press::Move(Dir::Down), false), (Press::A, false)], 12, || {}), None);
        assert_eq!(modal.session.as_ref().unwrap().focused_control(), Continue);
        assert_eq!(modal.choose_frame_press(&[(Press::A, false)], 13, || {}), Some(KeepLocalUpload));
    }

    #[test]
    fn w42_cloud_direction_and_a_cannot_activate_either_focus_in_any_order() {
        use ConflictAction::*;
        use ReviewControl::*;
        let visible = [Action(Cancel), Action(PlayWithoutSyncing)];
        for from in [Cancel, PlayWithoutSyncing] {
            let (dir, to) = if from == Cancel { (Dir::Right, PlayWithoutSyncing) } else { (Dir::Left, Cancel) };
            for presses in [
                [(Press::Move(dir), false), (Press::A, false)],
                [(Press::A, false), (Press::Move(dir), false)],
            ] {
                let mut modal = inert_launch_review();
                let session = modal.session.as_mut().unwrap();
                session.login_epoch = 7;
                session.origin = Some(client::LaunchScope {
                    owner: session.owner, login_epoch: 7, app_id: session.app_id,
                    turn: 9, phase: client::LaunchPhase::Cloud,
                });
                assert!(session.can_apply(PlayWithoutSyncing));
                session.set_focus(Action(from));
                assert_eq!(session.choose_presented_frame_press(&presses, 12, true, Some(&visible), || {}), None);
                assert_eq!(session.focused_control(), Action(to));
                assert_eq!(session.choose_presented_frame_press(
                    &[(Press::A, false)], 13, true, Some(&visible), || {}), Some(to));
                session.set_focus(Action(PlayWithoutSyncing));
                assert_eq!(session.choose_presented_frame_press(
                    &[(Press::A, false), (Press::Move(Dir::Left), false), (Press::B, false)],
                    14, true, Some(&visible), || {}), Some(Cancel));
            }
        }
    }

    #[test]
    fn m52b_unpaired_remote_metadata_cannot_be_reinterpreted_as_local_only() {
        let mut paired = sample_report(true);
        paired.conflicts[0].local_time = 1_767_225_601;
        paired.conflicts[0].cloud_time = 1_767_225_609;
        paired.files[0].time = paired.conflicts[0].cloud_time;
        assert!(report_ready(&paired));
        let (cloud, local) = review_file_version_labels(&paired.conflicts[0], paired.files.first());
        assert_ne!(cloud, local);
        assert_ne!(timestamp_label(paired.conflicts[0].local_time), timestamp_label(paired.conflicts[0].cloud_time));

        // The actor's genuine local-only row carries both cloud fields zero.
        // A missing listing can arrive with stale version metadata, and is
        // not evidence of a local-only upload or a partial restore.
        for (time, size) in [(paired.conflicts[0].cloud_time, 0),
            (0, paired.conflicts[0].cloud_size),
            (paired.conflicts[0].cloud_time, paired.conflicts[0].cloud_size)] {
            let mut incomplete = paired.clone();
            incomplete.conflicts[0].cloud_time = time;
            incomplete.conflicts[0].cloud_size = size;
            incomplete.files.remove(0);
            assert!(!report_ready(&incomplete));
            assert!(!same_live_report(&paired, &incomplete));
            for action in [ConflictAction::KeepLocalUpload, ConflictAction::UseCloudWithBackup] {
                assert!(!action_allowed(action, &incomplete, false));
            }
            assert!(action_allowed(ConflictAction::Cancel, &incomplete, false));
            assert_eq!(cloud_restore_choice(&incomplete), client::cloud::ConflictChoice::Cancel);
            let summary = ConflictSummary::from_report(&incomplete, DriveLocation::Internal);
            assert!(!summary.can_use_cloud);
            assert_eq!(summary.cloud_latest_time, 0);
            assert_eq!(summary.cloud_size_label(), "\u{2014}");
            assert_eq!(review_file_version_labels(&incomplete.conflicts[0], None).0, t!("Not measured"));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_conflict_file(ui, &incomplete.conflicts[0], None, false, 1.0,
                    Color32::WHITE, Color32::GRAY, Color32::BLUE);
            });
            textures.finish(&mut output);
            let printed = |wanted| output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.job.text == wanted && !t.galley.elided
                    && shape.clip_rect.contains_rect(Rect::from_min_size(t.pos, t.galley.size()))));
            assert!(printed(t!("Not measured")));
            assert!(!printed(t!("No cloud copy")));
        }

        // Missing time on an actually paired object, including explicit zero
        // bytes, is unknown date rather than missing remote data.
        let mut unknown_time = paired.clone();
        unknown_time.conflicts[0].cloud_time = 0;
        unknown_time.files[0].time = 0;
        unknown_time.conflicts[0].cloud_size = 0;
        unknown_time.files[0].size = 0;
        assert!(report_ready(&unknown_time));
        assert!(action_allowed(ConflictAction::UseCloudWithBackup, &unknown_time, false));
        let label = review_file_version_labels(&unknown_time.conflicts[0], unknown_time.files.first()).0;
        assert_eq!(label, format!("{} · {}", timestamp_label(0), ui::bytes(0)));
        let mut local_only = unknown_time.clone();
        local_only.files.remove(0);
        assert!(report_ready(&local_only));
        assert_eq!(review_file_version_labels(&local_only.conflicts[0], None).0, t!("No cloud copy"));
        assert_eq!(ConflictSummary::from_report(&local_only, DriveLocation::Internal).cloud_file_count, 1);
        assert!(action_allowed(ConflictAction::KeepLocalUpload, &local_only, false));
        assert!(action_allowed(ConflictAction::UseCloudWithBackup, &local_only, false));
        assert_eq!(cloud_restore_choice(&local_only), client::cloud::ConflictChoice::PerFile {
            keep_local: vec![local_only.conflicts[0].name.clone()], keep_cloud: vec![local_only.conflicts[1].name.clone()],
        });
    }

    #[test]
    fn m52b_pair_recovery_and_background_gap_require_new_independent_confirmation() {
        use ConflictAction::{Cancel, KeepLocalUpload, UseCloudWithBackup};
        use ReviewControl::{Action, Continue};
        for choice in [KeepLocalUpload, UseCloudWithBackup] {
            let mut original = sample_report(true);
            original.conflicts[0].local_time = 1_767_225_601;
            original.conflicts[0].cloud_time = 1_767_225_609;
            original.files[0].time = original.conflicts[0].cloud_time;
            let mut session=ReviewSession::open(7, original.app_id, PathBuf::from("synthetic/cloud"),
                original.clone(), None, DriveLocation::Internal, 10);
            session.observe_presentation(10, true);
            assert_eq!(session.click_control(Action(choice), 11), None);
            assert_eq!(session.selected_source(), Some(choice));
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(900.0,580.0));
            let rect=Rect::from_center_size(screen.center(),vec2(180.0,44.0));
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let edge=|pressed| egui::Event::PointerButton{pos:rect.center(),button:egui::PointerButton::Primary,
                pressed,modifiers:egui::Modifiers::NONE};
            let mut paint=|s:&mut ReviewSession, frame:u64, visible:bool, controls:bool, events| {
                let mut clicked=false;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:visible,
                    events,time:Some(frame as f64/60.0),..Default::default()},|ui|{
                    s.observe_presentation(frame,visible);
                    let id=s.presentation_identity(2,s.owner,s.login_epoch,screen,1.0,visible);
                    if visible&&controls&&s.armed(frame)&&s.control_enabled(Continue) {
                        clicked=ui.interact(rect,s.pointer_control_id(id,Continue,rect),Sense::click()).clicked();
                    }
                });
                textures.finish(&mut out);clicked
            };
            paint(&mut session,11,true,true,vec![egui::Event::PointerMoved(rect.center())]);
            assert!(!paint(&mut session,12,true,true,vec![edge(true)]));
            let mut missing=original.clone();
            missing.files.remove(0);
            // The exact old approval cannot be used if the async remote pair
            // is missing, even while the other file remains a valid copy.
            assert!(!session.admits_dispatch(choice,7,true,Some(&missing)));
            assert!(!paint(&mut session,13,false,false,vec![]));
            assert!(session.selected_source().is_none());

            let mut recovered=original.clone();
            recovered.conflicts[0].cloud_time=0;
            recovered.files[0].time=0; // actual listed copy; unknown date
            assert!(report_ready(&recovered));
            session.replace_presented_report(recovered.clone(),14);
            assert!(!paint(&mut session,14,true,true,vec![edge(false)]));
            assert_eq!(session.focused_control(),Action(Cancel));
            assert_eq!(session.click_control(Continue,15),None);
            assert_eq!(session.click_control(Action(choice),15),None);
            assert_eq!(session.selected_source(),Some(choice));
            assert_eq!(session.click_control(Continue,15),None);
            assert_eq!(session.click_control(Continue,16),Some(choice));
            assert!(session.admits_dispatch(choice,7,true,Some(&recovered)));
            assert!(!session.admits_dispatch(choice,7,true,Some(&original)));
            // Cancel is not a source or write request and retires the draft.
            assert_eq!(session.click_control(Action(choice),17),None);
            assert_eq!(session.click_control(Action(Cancel),18),Some(Cancel));
            assert_eq!(session.click_control(Continue,19),None);
        }
    }

    #[test]
    fn w42_conflict_metadata_distinguishes_unknowns_from_local_empty_and_no_cloud_copy() {
        let mut report = sample_report(true);
        report.conflicts[0].local_time = 0;
        report.conflicts[0].local_size = 0;
        report.conflicts[0].cloud_time = 0;
        report.conflicts[0].cloud_size = 0;
        report.files[0].time = 0;
        report.files[0].size = 0;
        report.files[0].size_reported = false;
        let partial = ConflictSummary::from_report(&report, DriveLocation::Internal);
        assert_eq!(partial.local_file_count, 2);
        assert_eq!(partial.cloud_file_count, 2);
        assert_eq!(timestamp_label(partial.local_latest_time), "\u{2014}");
        assert_eq!(timestamp_label(partial.cloud_latest_time), "\u{2014}");
        assert_eq!(partial.local_size_label(), ui::bytes(1024));
        assert_eq!(partial.cloud_size_label(), "\u{2014}");
        assert!(partial.can_use_cloud, "presentation does not alter restore authorization");

        report.conflicts.truncate(1);
        report.files.truncate(1);
        let empty_local = ConflictSummary::from_report(&report, DriveLocation::Internal);
        assert_eq!(empty_local.local_size_label(), ui::bytes(0));
        assert_eq!(empty_local.cloud_file_count, 1);
        assert_eq!(empty_local.cloud_size_label(), "\u{2014}");
        report.files.clear();
        let local_only = ConflictSummary::from_report(&report, DriveLocation::Internal);
        assert_eq!(local_only.cloud_file_count, 0);
        assert!(!local_only.can_use_cloud);
        assert_eq!(local_only.cloud_size_label(), "\u{2014}");
    }

    #[test]
    fn m45x_cloud_conflict_does_not_paint_same_second_from_another_version() {
        let report = sample_report(true);
        let c = &report.conflicts[0];
        let exact = &report.files[0];
        let other = model::CloudFile { size: exact.size + 1, ..exact.clone() };
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(650.0, 410.0));
        let unknown = format!("{} · {}", timestamp_label(0), review_size_label(None));
        let known = timestamp_label(exact.time);
        for (source, complete) in [(exact, true), (&other, false), (exact, true)] {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_conflict_file(ui, c, Some(source), false, 1.0, Color32::WHITE, Color32::GRAY, Color32::BLUE);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            let displayed = |needle: &str| output.shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text.contains(needle) => {
                    !text.galley.elided
                        && shape.clip_rect.contains_rect(Rect::from_min_size(text.pos, text.galley.size()))
                }
                _ => false,
            });
            assert_eq!(displayed(&known), complete);
            assert_eq!(displayed(&unknown), !complete);
            assert!(displayed(t!("Local saves")) && displayed(t!("Cloud saves")));
        }
    }

    #[test]
    fn w52_mixed_cloud_version_never_supplies_the_reviewed_time_or_size() {
        let mut report = sample_report(true);
        let known_time = report.files[0].time;
        let known_size = report.files[0].size;
        let exact = ConflictSummary::from_report(&report, DriveLocation::Internal);
        assert!(exact.cloud_latest_time > 0 && exact.can_use_cloud);
        for (time, size) in [(0, known_size), (known_time - 1, known_size),
            (known_time, known_size + 1)]
        {
            report.conflicts[0].cloud_time = time;
            report.conflicts[0].cloud_size = size;
            let summary = ConflictSummary::from_report(&report, DriveLocation::Internal);
            assert_eq!(summary.cloud_latest_time, 0);
            assert_eq!(summary.cloud_file_count, 2, "unverified is not absent");
            assert_eq!(summary.cloud_size_label(), "\u{2014}");
            assert!(!summary.can_use_cloud, "do not change exact-receipt admission");
            assert_eq!(
                review_cloud_file_label(&report.conflicts[0], report.files.first()),
                format!("{} · {}", timestamp_label(0), review_size_label(None)),
            );
            let (cloud, local) =
                review_file_version_labels(&report.conflicts[0], report.files.first());
            assert_eq!(cloud, format!("{} · {}", timestamp_label(0), review_size_label(None)));
            assert_eq!(local, format!("{} · {}", timestamp_label(report.conflicts[0].local_time),
                ui::bytes(report.conflicts[0].local_size)));
            assert_eq!(summary.local_latest_time, exact.local_latest_time);
            assert_eq!(summary.local_size_label(), exact.local_size_label());
        }
    }

    #[test]
    fn w52_cloud_game_name_paints_below_badge_and_above_reading_and_footer() {
        let long = "Synthetic game 長編史詩 ".repeat(40);
        for (view, h, s) in [(800.0, 600.0, 0.9), (1280.0, 800.0, 1.0), (1920.0, 1080.0, 1.42),
            (1920.0, 1080.0, 1.5)]
        {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(view, h));
            let mut header = Rect::NOTHING;
            let mut badge = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let width = cloud_review_width(view, 40.0 * s, s) - 56.0 * s;
                let inner = Rect::from_min_size(pos2(45.0 * s, 64.0 * s), vec2(width, h - 150.0 * s));
                let name = ReviewGameName::measure(ui.painter(), &long, inner.width(), s, s);
                let short = ReviewGameName::measure(ui.painter(), "Fixture", inner.width(), s, s);
                assert_eq!(short.galley.rows.len(), 1);
                assert!(name.header_h > short.header_h && name.galley.elided);
                let footer_top = inner.bottom() - 110.0 * s;
                let body = review_body(inner, inner.top() + name.header_h, footer_top, 16.0 * s,
                    95.0 * s, 46.0 * s);
                assert!(body.reading.height() >= 95.0 * s && body.reading.bottom() < footer_top);
                header = Rect::from_min_max(inner.min, pos2(inner.right(), body.reading.top()));
                let p = ui.painter().with_clip_rect(header);
                badge = paint::badge(&p, pos2(inner.right(), inner.top() + 18.0 * s),
                    Align2::RIGHT_CENTER, "Synthetic drive", 1.05 * s, Color32::BLUE, Color32::WHITE);
                name.paint(&p, inner.min, Color32::WHITE);
            });
            textures.finish(&mut out);
            let drawn = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(g) if g.galley.job.text.as_str() == long.as_str() => Some((shape.clip_rect, g)),
                _ => None,
            }).expect("the wrapped game name was painted");
            let (clip, title) = drawn;
            let ink = title.galley.rect.union(title.galley.mesh_bounds).translate(title.pos.to_vec2());
            assert_eq!(title.galley.rows.len(), 2);
            assert!(badge.bottom() < ink.top(), "game name must not intersect drive badge");
            assert!(header.contains_rect(ink) && clip.contains_rect(ink), "neither line may be clipped");
        }
    }

    #[test]
    fn w52_held_review_never_carries_an_old_confirmation_after_failure_or_another_game() {
        use ConflictAction::*;
        use ReviewControl::*;
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&client::Event::Link(client::Link::Online));
        let failed_scope = client::LaunchScope {
            owner: 7, login_epoch: 9, app_id: 440, turn: 17, phase: client::LaunchPhase::Cloud,
        };
        let observe = |state: &mut client::State, scope: client::LaunchScope| {
            let mut report = sample_report(true);
            report.app_id = scope.app_id;
            state.cloud_review_origins.insert(scope.app_id, (report.review.clone().unwrap(), Some(scope)));
            state.cloud.insert(scope.app_id, report);
            state.launch_scope = Some(scope);
            state.launch_outcome = Some(client::LaunchOutcome::HeldCloudReview);
        };
        let sync = |modal: &mut ReviewModal, state: &client::State, scope, frame| {
            let observed = current_held_review(state, scope).cloned();
            modal.sync_launch_hold(state.steam_id, observed.map(|report| (
                report.app_id, PathBuf::from("synthetic-install"), report,
                client::LaunchArgs::user(String::new()), DriveLocation::Internal,
            )), frame);
            if let Some(session) = modal.session.as_mut() {
                session.origin = Some(scope);
                session.login_epoch = state.launch_epoch;
            }
        };
        let mut modal = ReviewModal::default();
        observe(&mut state, failed_scope);
        sync(&mut modal, &state, failed_scope, 10);
        let session = modal.session.as_mut().unwrap();
        assert_eq!(session.click_control(Action(UseCloudWithBackup), 11), None);
        assert_eq!(session.selected_source(), Some(UseCloudWithBackup));

        // The old, otherwise matching report remains cached across the failure.
        state.launch_outcome = Some(client::LaunchOutcome::CloudFailed("synthetic failure".into()));
        assert!(current_held_review(&state, failed_scope).is_none());
        sync(&mut modal, &state, failed_scope, 12);
        assert!(!modal.is_open());
        assert_eq!(modal.choose_frame_press(&[(Press::A, false)], 12, || {}), None);

        for (frame, scope) in [
            (20, client::LaunchScope { turn: 18, ..failed_scope }),
            (30, client::LaunchScope { app_id: 441, turn: 19, ..failed_scope }),
        ] {
            observe(&mut state, scope);
            assert!(current_held_review(&state, failed_scope).is_none());
            sync(&mut modal, &state, scope, frame);
            let session = modal.session.as_mut().unwrap();
            assert_eq!(session.app_id, scope.app_id);
            assert_eq!(session.focused_control(), Action(Cancel));
            assert!(!session.control_enabled(Continue));
            assert_eq!(session.handle_press(Press::A, frame), None);
            assert!(session.control_enabled(Action(PlayWithoutSyncing)));
            session.set_focus(Action(PlayWithoutSyncing));
            let signals = [(Press::A, false), (Press::B, false)];
            let hardware = session.choose_presented_frame_press(&signals, frame + 1, true,
                Some(&[Action(PlayWithoutSyncing), Action(Cancel)]), || {});
            assert_eq!(apply_review_pointer(session, hardware, true, Some(Action(PlayWithoutSyncing)),
                frame + 1), Some(Cancel));
            assert!(session.resolving.is_none() && session.selected_source().is_none());
            assert_eq!(session.click_control(Action(KeepLocalUpload), frame + 2), None);
            assert_eq!(session.selected_source(), Some(KeepLocalUpload));
        }
    }

    #[test]
    fn w52_cloud_failed_successor_only_keeps_the_exact_accepted_choice_watch() {
        use client::{CloudChoiceStatus as S, CloudChoiceTicket, Event, LaunchOutcome as O,
            LaunchPhase, LaunchScope};
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: LaunchPhase::Cloud };
        let next = LaunchScope { turn: 12, ..scope };
        let report = sample_report(true);
        for bound in [false, true] {
            let mut state = client::State::default();
            state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
            state.apply(&Event::Link(client::Link::Online));
            state.apply(&Event::LaunchScoped { scope, outcome: O::Begun });
            state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 9, app_id: 440,
                report: report.review.clone().unwrap(), origin: Some(scope) });
            state.apply(&Event::CloudReport { report: report.clone(),
                held_launch: Some(client::LaunchArgs::user(String::new())) });
            state.apply(&Event::LaunchScoped { scope, outcome: O::HeldCloudReview });
            assert!(current_held_review(&state, scope).is_some());
            let ticket = CloudChoiceTicket::prepare(7, 9, Some(scope), &report).unwrap();
            let unrelated = CloudChoiceTicket::prepare(7, 9, Some(scope), &report).unwrap();
            let mut session = ReviewSession::open(7, 440, "fixture/game".into(), report.clone(),
                Some(client::LaunchArgs::user(String::new())), DriveLocation::Internal, 10);
            session.origin = Some(scope);
            session.login_epoch = 9;
            session.watch = Some(ChoiceWatch::new(ticket.clone()));
            let mut modal = ReviewModal::default();
            modal.session = Some(session);
            assert!(!held_review_displaced_by_failure(&state, scope, &report,
                modal.session.as_ref().unwrap().watch.as_ref()));

            // The same AppID and even the same old review token do not bind
            // the successor. Only an actor acceptance for this exact ticket
            // can keep this pending choice presentation on its own turn.
            state.apply(&Event::LaunchScoped { scope: next, outcome: O::Begun });
            let accepted = if bound { ticket.clone() } else { unrelated.clone() };
            state.apply(&Event::CloudChoiceReceipt { ticket: accepted.clone(),
                status: S::Accepted { scope: Some(next) } });
            state.apply(&Event::LaunchScoped { scope: next, outcome: O::CloudFailed("fixture".into()) });
            assert!(state.matches_applied_launch_outcome(&next, &O::CloudFailed("fixture".into())));
            assert!(current_held_review(&state, scope).is_none());
            // This is also the real no-reopen predicate for the Library
            // pending record after a mode switch/reconnect.
            assert_eq!(held_review_displaced_by_failure(&state, scope, &report,
                modal.session.as_ref().unwrap().watch.as_ref()), !bound);
            let had = modal.begin_sync(12);
            modal.retire_invalid_session(&state, crate::offline_ui::cloud_live(&state));
            modal.finish_sync(had, 12);
            assert_eq!(modal.session.is_some(), bound);
            if bound {
                let session = modal.session.as_mut().unwrap();
                assert!(session.watch.as_ref().unwrap().current(&state));
                assert!(!session.can_apply(ConflictAction::PlayWithoutSyncing));
                assert!(!session.can_apply(ConflictAction::UseCloudWithBackup));
                session.watch.as_mut().unwrap().observe(&state);
                assert!(session.watch.as_ref().unwrap().admitted());
                assert!(session.watch.as_ref().unwrap().can_cancel());
            } else {
                assert!(modal.is_open(), "retired frame still owns queued input");
                assert_eq!(modal.choose_frame_press(&[(Press::A, false), (Press::B, false)],
                    12, || {}), None);
                assert!(!modal.begin_sync(13));
                assert!(!modal.is_open());
            }
            // Presentation retirement does not erase or reinterpret the
            // independent actor acceptance, or issue any cloud/launch action.
            assert!(state.cloud_choice_receipts.contains_key(&accepted.request_id()));
        }
    }

    #[test]
    fn w52_cloud_held_review_retires_offline_or_new_login_before_input() {
        use ConflictAction::*;
        use ReviewControl::*;
        let scope = client::LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11,
            phase: client::LaunchPhase::Cloud };
        for offline in [true, false] {
            let report = sample_report(true);
            let mut state = client::State::default();
            state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 9 });
            state.apply(&client::Event::Link(client::Link::Online));
            state.launch_scope = Some(scope);
            state.launch_outcome = Some(client::LaunchOutcome::HeldCloudReview);
            state.cloud.insert(440, report.clone());
            state.cloud_review_origins.insert(440, (report.review.clone().unwrap(), Some(scope)));
            let mut modal = ReviewModal::default();
            modal.sync_launch_hold(7, Some((440, "fixture/game".into(), report,
                client::LaunchArgs::user(String::new()), DriveLocation::Internal)), 10);
            let s = modal.session.as_mut().unwrap();
            s.origin = Some(scope);
            s.login_epoch = 9;
            assert_eq!(s.click_control(Action(UseCloudWithBackup), 11), None);
            assert_eq!(s.selected_source(), Some(UseCloudWithBackup));
            s.set_focus(Action(PlayWithoutSyncing));
            if offline {
                state.apply(&client::Event::Link(client::Link::Offline));
            } else {
                state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 10 });
            }
            // Same helper runs both at sync and actual input renderer.
            let had = modal.begin_sync(12);
            modal.retire_invalid_session(&state, crate::offline_ui::cloud_live(&state));
            modal.finish_sync(had, 12);
            assert!(modal.session.is_none() && modal.is_open());
            assert_eq!(modal.choose_frame_press(&[(Press::A, false), (Press::B, false)],
                12, || {}), None);
            assert_eq!(modal.choose_frame_press(&[(Press::B, false)], 12, || {}), None);
            assert!(current_held_review(&state, scope).is_none());
            assert!(!modal.begin_sync(13));
            assert!(!modal.is_open());
        }
    }

    #[test]
    fn w52_cloud_reflow_retires_hidden_footer_focus_and_held_contact_before_paint() {
        use ConflictAction::*;
        use ReviewControl::*;
        let cancel = Action(Cancel);
        let offline = Action(PlayWithoutSyncing);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 850.0));
        let rows = w46_compare_fixture();
        let mut modal = inert_launch_review();
        let s = modal.session.as_mut().unwrap();
        s.login_epoch = 7;
        s.origin = Some(client::LaunchScope {
            owner: s.owner, login_epoch: 7, app_id: s.app_id, turn: 9, phase: client::LaunchPhase::Cloud,
        });
        s.set_focus(offline);
        assert!(s.control_enabled(offline) && s.selected_source().is_none());

        struct Shot {
            focus: ReviewControl, recovered: bool, result: Option<ConflictAction>,
            offline: Option<Rect>, reading: Rect, revision: u64,
        }
        let mut pass = |frame: u64, scale: f32, collapse: bool, events, presses: &[(Press, bool)]| {
            let mut shot = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(frame as f64 / 60.0),
                events, ..Default::default()
            }, |ui| {
                let labels = [(Continue, "Continue"), (cancel, "Cancel"),
                    (offline, "Launch without synchronizing the two very long synthetic device names")];
                let width = 300.0 * scale;
                let inner = Rect::from_min_size(pos2(32.0, 20.0), vec2(width, 790.0));
                let (_, one_row) = measure_review_footer(ui, &labels[1..2], width, scale, scale, true);
                let budget = if collapse { one_row } else { inner.height() };
                let (buttons, height, cancel_only) = fit_review_footer(ui, &labels, width, scale, scale, true, budget, budget);
                assert_eq!(cancel_only, collapse);
                let offset = vec2(inner.left(), inner.bottom() - height - 8.0);
                let body = review_body(inner, 82.0, offset.y - 42.0 * scale, 12.0 * scale,
                    1500.0 * scale, 48.0 * scale);
                let strip = body.source_strip.unwrap();
                let left = Rect::from_min_max(strip.min, pos2(strip.center().x - 4.0, strip.bottom()));
                let right = Rect::from_min_max(pos2(strip.center().x + 4.0, strip.top()), strip.max);
                let targets = painted_review_targets(s, [(UseCloudWithBackup, left), (KeepLocalUpload, right)],
                    strip, &buttons, offset, inner, !cancel_only);
                let recovered = s.reconcile_painted_focus(&targets);
                let focus = s.focused_control();
                let painted = ReviewPresentation::Painted(&targets);
                let identity = s.presentation_identity(1, s.owner, s.login_epoch, inner, scale, true);
                let mut clicked = None;
                let mut offline_rect = None;
                for button in &buttons {
                    let rect = button.local.translate(offset);
                    let enabled = painted.contains(button.control);
                    if enabled && button.control == offline { offline_rect = Some(rect); }
                    let state = if !enabled { zoo::ZooButtonState::Disabled }
                        else if focus == button.control { zoo::ZooButtonState::Focused }
                        else { zoo::ZooButtonState::Idle };
                    paint_review_footer_button(ui.painter(), rect, button.steam_label.clone().unwrap(), state, scale);
                    if enabled && !recovered && ui.interact(rect,
                        s.pointer_control_id(identity, button.control, rect), Sense::click()).clicked() {
                        clicked = Some(button.control);
                    }
                }
                assert!(painted.contains(focus), "focus must be painted on the same pass, before any Move");
                let reading_id = s.reading_id();
                review_scroller(ui, body.reading, reading_id, 0, 0, scale, |ui| {
                    s.reading.reflow(true, ui.available_width(), scale, 0.0);
                    paint_conflict_content(ui, &rows, &mut s.reading, scale, Color32::WHITE, Color32::GRAY, Color32::BLUE);
                });
                let hardware = s.route_review_press(presses, frame, !recovered, painted, || {});
                let result = apply_review_pointer(s, hardware, !presses.is_empty(), clicked, frame);
                shot = Some(Shot { focus, recovered, result, offline: offline_rect,
                    reading: body.reading, revision: s.source_revision });
            });
            textures.finish(&mut output);
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.text().ends_with("Cancel"))));
            shot.unwrap()
        };
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let touch = |pos, phase| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(2), phase, pos, force: None,
        };
        let initial = pass(11, 1.25, false, vec![], &[]);
        let point = initial.offline.unwrap().center();
        assert_eq!(initial.focus, offline);
        assert!(!initial.recovered && initial.result.is_none());
        assert!(pass(12, 1.25, false, vec![egui::Event::PointerMoved(point), pointer(point, true)], &[]).result.is_none());
        let narrow = pass(13, 1.5, true, vec![], &[(Press::A, false)]);
        assert!(narrow.recovered && narrow.offline.is_none() && narrow.result.is_none());
        assert_eq!(narrow.focus, cancel);
        assert_ne!(initial.revision, narrow.revision);
        let restored = pass(14, 1.25, false, vec![pointer(point, false)], &[]);
        assert_eq!(restored.offline, initial.offline, "same old release geometry");
        assert_eq!(restored.focus, cancel);
        assert!(!restored.recovered && restored.result.is_none());

        // The reading viewport owns the touch; repeatedly changing the full
        // footer does not navigate to an affirmative action or spend the release.
        let p = restored.reading.center();
        let q = p - vec2(0.0, 56.0);
        for shot in [
            pass(15, 1.25, false, vec![touch(p, egui::TouchPhase::Start),
                egui::Event::PointerMoved(p), pointer(p, true)], &[]),
            pass(16, 1.42, true, vec![touch(q, egui::TouchPhase::Move), egui::Event::PointerMoved(q)], &[]),
            pass(17, 1.0, false, vec![touch(q, egui::TouchPhase::End), pointer(q, false), egui::Event::PointerGone], &[]),
            pass(18, 1.5, true, vec![], &[]),
        ] {
            assert_eq!(shot.focus, cancel);
            assert!(!shot.recovered && shot.result.is_none());
        }
        assert_eq!(pass(19, 1.25, false, vec![], &[(Press::A, false), (Press::B, false)]).result, Some(Cancel));
        assert!(s.selected_source().is_none() && s.resolving.is_none());
    }

    #[test]
    fn w52_cloud_wrapped_footer_follows_painted_rows_without_spending_confirm() {
        use ConflictAction::*;
        use ReviewControl::*;

        for scale in [1.0, 1.25, 1.42, 1.5] {
            let card = |x, y, w, h| Rect::from_min_size(pos2(x * scale, y * scale), vec2(w, h) * scale);
            let mut modal = inert_launch_review();
            let session = modal.session.as_mut().unwrap();
            session.login_epoch = 7;
            session.origin = Some(client::LaunchScope {
                owner: session.owner, login_epoch: 7, app_id: session.app_id,
                turn: 9, phase: client::LaunchPhase::Cloud,
            });
            let cancel = Action(Cancel);
            let offline = Action(PlayWithoutSyncing);
            let cloud = Action(UseCloudWithBackup);
            let local = Action(KeepLocalUpload);
            assert!(session.control_enabled(offline));
            assert_eq!(session.focused_control(), cancel);

            // Long localized actions can occupy their own footer row.
            // Continue is disabled and is not a navigation target.
            let targets = [
                (cloud, card(0.0, 0.0, 150.0, 140.0)),
                (local, card(160.0, 0.0, 150.0, 140.0)),
                (cancel, card(145.0, 176.0, 82.0, 44.0)),
                (offline, card(0.0, 230.0, 250.0, 44.0)),
            ];
            let mut cue_count = 0;
            let mut press = |s: &mut ReviewSession, frame, inputs: &[(Press, bool)]| {
                s.route_review_press(inputs, frame, true, ReviewPresentation::Painted(&targets),
                    || cue_count += 1)
            };
            assert_eq!(press(session, 11, &[(Press::Move(Dir::Right), false)]), None);
            assert_eq!(session.focused_control(), cancel, "Right must not wrap into the next row");
            assert_eq!(press(session, 12, &[(Press::A, false), (Press::Move(Dir::Down), false)]), None);
            assert_eq!(session.focused_control(), offline);
            assert_eq!(press(session, 13, &[(Press::Move(Dir::Up), false), (Press::A, false)]), None);
            assert_eq!(session.focused_control(), cancel, "the preceding footer row is reached before source cards");
            assert_eq!(press(session, 14, &[(Press::Move(Dir::Up), false)]), None);
            assert_eq!(session.focused_control(), local);
            assert_eq!(press(session, 15, &[(Press::Move(Dir::Down), false)]), None);
            assert_eq!(session.focused_control(), cancel, "an unstaged source returns to safe Cancel");
            let clipped = &targets[..3];
            assert_eq!(session.route_review_press(&[(Press::Move(Dir::Down), false)], 16, true,
                ReviewPresentation::Painted(clipped), || {}), None);
            assert_eq!(session.focused_control(), cancel, "an unpainted action cannot hold focus");
            assert_eq!(session.route_review_press(&[(Press::A, false), (Press::B, false)], 17, true,
                ReviewPresentation::Painted(clipped), || {}), Some(Cancel));
            assert_eq!(cue_count, 4);
            assert!(session.selected_source().is_none());

            session.set_focus(local);
            assert_eq!(session.route_review_press(&[(Press::A, false)], 18, true,
                ReviewPresentation::Painted(&targets), || {}), None);
            assert_eq!(session.selected_source(), Some(KeepLocalUpload));
            let mut with_continue = targets.to_vec();
            with_continue.push((Continue, card(0.0, 176.0, 135.0, 44.0)));
            assert_eq!(session.route_review_press(&[(Press::Move(Dir::Down), false), (Press::A, false)],
                19, true, ReviewPresentation::Painted(&with_continue), || {}), None);
            assert_eq!(session.focused_control(), Continue);
            assert_eq!(session.route_review_press(&[(Press::A, true)], 20, true,
                ReviewPresentation::Painted(&with_continue), || {}), None);
            assert_eq!(session.route_review_press(&[(Press::A, false)], 21, true,
                ReviewPresentation::Painted(&with_continue), || {}), Some(KeepLocalUpload));
        }
    }

    #[test]
    fn w43_cloud_conflict_cards_and_rows_distinguish_explicit_zero_from_missing() {
        let mut report = sample_report(true);
        let ready = ConflictSummary::from_report(&report, DriveLocation::Internal).can_use_cloud;
        report.conflicts[0].cloud_size = 0;
        report.files[0].size = 0;
        let summary = |r: &CloudReport| ConflictSummary::from_report(r, DriveLocation::Internal);
        let first_label = |r: &CloudReport| review_cloud_file_label(&r.conflicts[0], r.files.first());

        assert_eq!(summary(&report).cloud_size_label(), ui::bytes(1_536));
        assert!(first_label(&report).ends_with(&ui::bytes(0)));
        assert_eq!(summary(&report).can_use_cloud, ready);

        report.conflicts[1].cloud_size = 0;
        report.files[1].size = 0;
        assert_eq!(summary(&report).cloud_size_label(), ui::bytes(0));
        report.files[0].size_reported = false;
        assert_eq!(summary(&report).cloud_size_label(), "\u{2014}");
        assert!(first_label(&report).ends_with("\u{2014}"));
        assert_eq!(summary(&report).can_use_cloud, ready);

        report.conflicts[0].cloud_size = 42;
        report.files[0].size = 42;
        assert!(first_label(&report).ends_with(&ui::bytes(42)), "legacy positive row is still readable");
        assert_eq!(summary(&report).cloud_size_label(), "\u{2014}", "legacy positive is not completeness");
        report.files[0].size_reported = true;
        report.conflicts[0].cloud_time += 1;
        assert!(first_label(&report).ends_with("\u{2014}"), "proof cannot cross versions");
        assert_eq!(summary(&report).cloud_size_label(), "\u{2014}");
        assert_eq!(review_cloud_file_label(&report.conflicts[0], None), t!("Not measured").to_owned());
        // The true local-only case remains distinct from the unavailable
        // cloud metadata above.
        assert_eq!(review_cloud_file_label(&sample_local_only_report().conflicts[0], None),
            t!("No cloud copy").to_owned());
    }

    #[test]
    fn w42_cloud_two_long_versions_wrap_without_clipping_source_targets() {
        let stamps = [
            "Remote 2099-12-31 23:59:59 / very long synthetic source name UTC+13:45 ".repeat(24),
            "Local 1999-01-01 00:00:00 / distinct synthetic source name UTC-11:30 ".repeat(24),
        ];
        for (w, h, s) in [(1280.0, 800.0, 1.0), (1920.0, 1080.0, 1.42), (1920.0, 1080.0, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let theme = ui::Theme::daylight();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let width = cloud_review_width(w, 40.0 * s, s);
                let inner_w = width - 56.0 * s;
                let gap = zoo::MODAL_DUAL_COLUMN_GAP_CSS * s;
                let col_w = (inner_w - gap) / 2.0;
                let rows = stamps.each_ref().map(|stamp| layout_meta_rows(ui.painter(), &theme, s, col_w,
                    &[("Modified", stamp.clone()), ("Total size", review_size_label(None))]));
                let compare_h = meta_card_height(s, &rows[0]).max(meta_card_height(s, &rows[1]));
                for (i, side) in rows.iter().enumerate() {
                    let rect = Rect::from_min_size(pos2(i as f32 * (col_w + gap), 0.0), vec2(col_w, compare_h));
                    let g = &side[0].value;
                    let value_allowed = rect.shrink(14.0 * s);
                    let y = value_allowed.top() + 34.0 * s
                        + if side[0].stacked { side[0].label.size().y } else { 0.0 };
                    let bounds = Rect::from_min_size(pos2(value_allowed.right() - g.size().x, y), g.size());
                    assert_eq!(g.job.text.as_str(), stamps[i].as_str());
                    assert!(!g.elided && g.rows.len() > 1 && value_allowed.expand(0.1).contains_rect(bounds));
                    paint_meta_card(ui.painter(), &theme, s, true, rect, "",
                        if i == 0 { "Cloud saves" } else { "Local saves" }, side, theme.accent);
                }
                let inner = Rect::from_min_size(pos2(0.0, 0.0), vec2(inner_w, h - 120.0 * s));
                let footer_top = inner.bottom() - 54.0 * s;
                let body = review_body(inner, 66.0 * s, footer_top, 16.0 * s, 60.0 * s + compare_h, 46.0 * s);
                let strip = body.source_strip.expect("two long versions require a reading viewport");
                let cloud = Rect::from_min_size(strip.min, vec2(col_w, strip.height()));
                let local = cloud.translate(vec2(col_w + gap, 0.0));
                assert!(strip.expand(0.1).contains_rect(cloud) && strip.expand(0.1).contains_rect(local));
                assert!(cloud.right() < local.left() && body.reading.bottom() < strip.top() && strip.bottom() < footer_top);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_cloud_manual_scale_measures_large_text_before_arming_controls() {
        let title = "Local saves on a synthetic drive / Lokale Sicherungsdateien";
        let game = "Synthetic long title / Sehr langer Spielname ".repeat(12);
        let warning = "Review the exact copy before continuing. Back will leave the files unchanged. ";
        let labels = [
            (ReviewControl::Continue, "Continue with the reviewed copy"),
            (ReviewControl::Action(ConflictAction::Cancel), "Cancel without modifying files"),
        ];
        for ((width, height, req), factor) in [(1280.0, 800.0, 1.0_f32),
            (1920.0, 1080.0, 1.42), (1920.0, 1080.0, 1.5), (960.0, 600.0, 1.5)]
            .into_iter().flat_map(|view| [(view, 1.0_f32), (view, 1.5_f32)])
        {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let theme = ui::Theme::daylight();
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let s = req.min(screen.width() / 700.0).min(screen.height() / 620.0);
                let text_s = s * factor;
                let outer = cloud_review_width(screen.width(), 26.0 * s, s);
                let inner_w = outer - 56.0 * s;
                let gap = 16.0 * s;
                let w = (inner_w - gap) / 2.0;
                let p = ui.painter();
                let report_rows = [("Modified", String::from("2099-12-31 23:59:59 UTC+13:45")),
                    ("Total size", String::from("\u{2014}")), ("Files", String::from("8"))];
                let card = ReviewMetaCard::measure(p, &theme, s, text_s, w, title, &report_rows);
                assert!(!card.title.elided);
                assert_eq!(card.title.job.text, title);
                assert!(card.first_row_offset >= card.title.size().y + 9.0 * s);
                assert!(card.rows.iter().all(|r| !r.label.elided && !r.value.elided));
                assert_eq!(card.rows[1].value.job.text, "\u{2014}");
                let pos = pos2(30.0, 35.0);
                card.paint(p, &theme, s, true, Rect::from_min_size(pos, vec2(w, card.height)), "", theme.accent);

                let header = ReviewGameName::measure(p, &game, inner_w, s, text_s);
                assert!(header.galley.rows.len() <= 2);
                let warn = review_wrapped(p, &warning.repeat(2), w::font(15.5 * text_s), theme.text,
                    inner_w - 26.0 * s);
                let inner = Rect::from_min_size(pos2(0.0, 0.0), vec2(inner_w, screen.height() - 120.0 * s));
                let source_h = (44.0 * s).max(44.0);
                let budget = review_footer_budget(inner.height() + 56.0 * s, 28.0 * s, header.header_h,
                    warn.size().y.max(20.0 * s) + 10.0 * s, source_h, s);
                let (buttons, footer_h, cancel_only) = fit_review_footer(ui, &labels, inner_w, s, text_s, true, budget, budget);
                assert!(!cancel_only && buttons.len() == 2, "choice available at {req}/{factor}");
                assert!(buttons.iter().all(|button| button.label_complete));
                let (only, _, fallback) = fit_review_footer(ui, &labels, inner_w, s, text_s, true, 1.0, footer_h);
                assert!(fallback && only.len() == 1 && only[0].label_complete);
                assert_eq!(only[0].control, ReviewControl::Action(ConflictAction::Cancel));
                let pinned = review_warning_rect(inner, inner.bottom() - footer_h, &warn, s);
                let body = review_body(inner, header.header_h, pinned.top(), 16.0 * s,
                    (card.height + 600.0 * s).max(900.0 * s), source_h);
                let strip = body.source_strip.expect("long comparison scrolls below the header");
                assert!(body.reading.height() >= 24.0 * s);
                assert!(body.reading.bottom() < strip.top() && strip.bottom() < pinned.top());
                assert!(header.header_h <= body.reading.top() && pinned.bottom() <= inner.bottom() - footer_h + 0.01);
            });
            textures.finish(&mut rendered);
            assert!(rendered.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.job.text == title && !text.galley.elided)));
        }
    }

    #[test]
    fn w52_cloud_manual_scale_retires_staged_choice_but_keeps_owned_back() {
        use ConflictAction::{Cancel, KeepLocalUpload};
        use ReviewControl::{Action, Continue};
        let old = sample_report(true);
        let mut session = ReviewSession::open(7, old.app_id, PathBuf::from("fixture/copy"),
            old.clone(), None, DriveLocation::Internal, 10);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        session.observe_layout_scope(view, 1.0, 1.0, 1.0, 10);
        assert_eq!(session.click_control(Action(KeepLocalUpload), 11), None);
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));
        session.set_focus(Continue);
        let before = session.source_revision;
        session.observe_layout_scope(view, 1.0, 1.5, 1.0, 12);
        assert_ne!(before, session.source_revision);
        assert_eq!(session.focused_control(), Action(Cancel));
        assert!(session.selected_source().is_none());
        assert_eq!(session.click_control(Continue, 12), None);
        assert_eq!(session.handle_press(Press::B, 12), Some(Cancel), "owned Back remains a veto");

        // A late replacing report is a different receipt even at the same
        // geometry. Preserving the reading view never permits the old draft.
        let mut next = old.clone();
        next.review = Some(Arc::new(()));
        session.replace_presented_report(next, 13);
        assert!(!session.admits_dispatch(KeepLocalUpload, 7, true, Some(&old)));
        assert_eq!(session.click_control(Continue, 14), None);
    }

    #[test]
    fn w52_cloud_density_identity_keeps_reading_but_retires_old_source_contact() {
        use ConflictAction::{Cancel, KeepLocalUpload};
        use ReviewControl::{Action, Continue};
        let original = sample_report(true);
        let mut session = ReviewSession::open(7, original.app_id, PathBuf::from("fixture/copy"),
            original.clone(), None, DriveLocation::Internal, 10);
        let viewport = Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,800.0));
        let card = Rect::from_min_size(pos2(100.0,100.0),vec2(600.0,420.0));
        let contact = Rect::from_min_size(pos2(150.0,450.0),vec2(180.0,48.0));
        session.observe_layout_scope(viewport,1.0,1.5,1.0,10);
        let reading = session.reading_id();
        assert_eq!(session.click_control(Action(KeepLocalUpload),11),None);
        assert_eq!(session.selected_source(),Some(KeepLocalUpload));
        session.set_focus(Continue);
        let first = session.presentation_identity(4,7,session.login_epoch,card,1.0,true);
        let pointer = session.pointer_control_id(first,Continue,contact);
        let revision = session.source_revision;
        session.observe_layout_scope(viewport,1.0,1.5,1.0,12);
        assert_eq!(session.source_revision,revision, "same geometry does not retire a live review");
        assert_eq!(first,session.presentation_identity(4,7,session.login_epoch,card,1.0,true));

        // Density alone at identical logical bounds is a new presentation,
        // and the exact old affirmative contact can no longer confirm.
        session.observe_layout_scope(viewport,1.0,1.5,1.25,13);
        let second = session.presentation_identity(4,7,session.login_epoch,card,1.0,true);
        assert_ne!(first,second);
        assert_ne!(pointer,session.pointer_control_id(second,Continue,contact));
        assert_ne!(revision,session.source_revision);
        assert_eq!(reading,session.reading_id());
        assert!(session.selected_source().is_none());
        assert_eq!(session.click_control(Continue,13),None);
        assert_eq!(session.handle_press(Press::B,13),Some(Cancel));

        // Keep the same display geometry but change the exact conflict token.
        // A replacement must own its own identity and cannot dispatch the old.
        let mut replacement = original.clone();
        replacement.review = Some(Arc::new(()));
        session.replace_presented_report(replacement,14);
        let replaced = session.presentation_identity(4,7,session.login_epoch,card,1.0,true);
        assert_ne!(second,replaced);
        assert_eq!(reading,session.reading_id());
        assert!(!session.admits_dispatch(KeepLocalUpload,7,true,Some(&original)));
        assert_eq!(session.click_control(Continue,15),None);
    }

    fn raw_review_key(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false,
            modifiers: egui::Modifiers::NONE }
    }

    struct RawReviewFixture {
        ctx: egui::Context,
        textures: crate::test_textures::FrameTextures,
        root: BigPicture,
        scale: f32,
        cancel_rect: Option<Rect>,
    }

    impl RawReviewFixture {
        fn new(scale: f32) -> Self {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            Self { ctx, textures: crate::test_textures::FrameTextures::default(),
                root: BigPicture::default(), scale, cancel_rect: None }
        }

        fn frame(&mut self, modal: &mut ReviewModal, frame: u64, visit: u64,
            events: Vec<egui::Event>, pad: &[Press], fits: bool, click: Option<ReviewControl>,
        ) -> Option<ConflictAction> {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 720.0));
            let mut chosen = None;
            self.cancel_rect = None;
            let mut out = self.ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(frame as f64 / 10.0), focused: true,
                events, ..Default::default()
            }, |ui| {
                use super::super::input;
                let (keys, evidence) = input::keyboard_cloud_review(ui.ctx(), false, false);
                self.root.queued.extend_from_slice(pad);
                let mut batch = self.root.drain_presses(keys, frame as f64);
                if let Some(back) = evidence.preferred_root_back(&batch) {
                    batch.clear();
                    batch.push(back);
                }
                let batch = evidence.into_review_presses(batch);
                let Some(session) = modal.session.as_mut() else { return; };
                session.observe_presentation(frame, true);
                session.observe_input_scope(frame, visit, session.owner, session.login_epoch);
                let owned = session.armed(frame);

                // Use the real measured labels and painted-target admission.
                // Existing tests can still inject the candidate control; the
                // timeout regression sends genuine raw down/up into the same ID.
                let cancel = ReviewControl::Action(ConflictAction::Cancel);
                let labels: Vec<_> = session.footer_controls().into_iter()
                    .map(|control| (control, if control == cancel { session.cancel_label() } else { control.label() })).collect();
                let (buttons, _, _) = fit_review_footer(ui, &labels, 780.0, 1.0, self.scale, true,
                    220.0, 220.0);
                let clip = if fits { screen } else { Rect::ZERO };
                let targets = painted_review_targets(session,
                    [(ConflictAction::UseCloudWithBackup, Rect::ZERO),
                     (ConflictAction::KeepLocalUpload, Rect::ZERO)],
                    Rect::ZERO, &buttons, vec2(32.0, 380.0), clip, fits);
                let activate = batch.iter().any(|&(press, _)| matches!(
                    press, Press::A | Press::B | Press::Move(_) | Press::Scroll(_)));
                let hardware = session.route_review_press_in_presentation(&batch, frame, owned,
                    owned && fits, ReviewPresentation::Painted(&targets), || {});
                let click = click.filter(|control| targets.iter().any(|(target, _)| target == control));
                let cancel_rect = targets.iter().find(|(control, _)| *control == cancel).map(|(_, bounds)| *bounds);
                self.cancel_rect = cancel_rect;
                let raw_click = cancel_rect.filter(|_| owned && fits).and_then(|rect| {
                    let identity = session.presentation_identity(visit, session.owner,
                        session.login_epoch, screen, self.scale, true);
                    ui.interact(rect, session.pointer_control_id(identity, cancel, rect), Sense::click())
                        .clicked().then_some(cancel)
                });
                chosen = apply_review_pointer(session, hardware, activate, raw_click.or(click), frame);
            });
            self.textures.finish(&mut out);
            chosen
        }
    }

    fn stage_root_review_source(modal: &mut ReviewModal) {
        use ConflictAction::KeepLocalUpload;
        let session = modal.session.as_mut().unwrap();
        assert_eq!(session.click_control(ReviewControl::Action(KeepLocalUpload), 11), None);
        session.set_focus(ReviewControl::Continue);
        assert_eq!(session.selected_source(), Some(KeepLocalUpload));
    }

    #[test]
    fn cloud_root_raw_escape_cancels_exact_owned_review_once() {
        use egui::Key::Escape;
        for scale in [1.0, 1.5] {
            let mut modal = inert_launch_review();
            let mut fixture = RawReviewFixture::new(scale);
            assert_eq!(fixture.frame(&mut modal, 10, 1, vec![raw_review_key(Escape, true)], &[],
                true, None), None, "the opening frame cannot take Back");
            assert_eq!(fixture.frame(&mut modal, 11, 1, vec![raw_review_key(Escape, true)], &[],
                true, None), None, "held no-release repeat");
            assert_eq!(fixture.frame(&mut modal, 12, 1, vec![raw_review_key(Escape, false)], &[],
                true, None), None);
            let result = fixture.frame(&mut modal, 13, 1, vec![raw_review_key(Escape, true)],
                &[], false, None);
            assert_eq!(inert_request_sink(&modal, result), [ConflictAction::Cancel]);
            assert_eq!(fixture.frame(&mut modal, 14, 1, vec![raw_review_key(Escape, true)], &[],
                true, None), None, "repeat never sends a second cancel");
            assert_eq!(fixture.frame(&mut modal, 15, 1, vec![raw_review_key(Escape, true)], &[Press::B],
                true, None), Some(ConflictAction::Cancel), "real pad Back still outranks a stale Escape");
        }
    }


    fn cloud_held_timeout_fixture() -> (ReviewModal, client::State, client::LaunchScope, CloudReport) {
        use client::{Event, LaunchOutcome, LaunchPhase, LaunchScope};
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: LaunchPhase::Cloud };
        let report = sample_report(true);
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: scope.owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: scope.owner, epoch: scope.login_epoch });
        state.apply(&Event::Link(client::Link::Online));
        state.launch_scope = Some(scope);
        state.launch_outcome = Some(LaunchOutcome::HeldCloudReview);
        state.cloud.insert(scope.app_id, report.clone());
        state.cloud_review_origins.insert(scope.app_id, (report.review.clone().unwrap(), Some(scope)));
        let mut modal = ReviewModal::default();
        modal.sync_launch_hold(scope.owner, Some((scope.app_id, "fixture/game".into(), report.clone(),
            client::LaunchArgs::user(String::new()), DriveLocation::Internal)), 10);
        let session = modal.session.as_mut().unwrap();
        session.origin = Some(scope);
        session.login_epoch = scope.login_epoch;
        assert_eq!(session.held_cancel_scope(&state), Some(scope));
        (modal, state, scope, report)
    }

    #[test]
    fn w53_m34d_held_cancel_timeout_raw_back_escape_pointer_only_backgrounds() {
        use std::time::{Instant, Duration};
        let child = "AURORA_TEST_M34D_CLOUD_BACK_LOCALES";
        if std::env::var_os(child).is_none() {
            let thread = std::thread::current();
            let test = thread.name().expect("named test thread");
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test]).env(child, "1").output().unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(result.status.success() && stdout.contains("1 passed"), "{stdout}{}",
                String::from_utf8_lossy(&result.stderr));
            return;
        }
        let cancel = ReviewControl::Action(ConflictAction::Cancel);
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            i18n::set_language(lang);
            for scale in [1.0, 1.42, 1.5] {
                for input in 0..3 {
                    let (mut modal, mut state, scope, report) = cloud_held_timeout_fixture();
                    let mut fixture = RawReviewFixture::new(scale);
                    fixture.ctx.set_pixels_per_point(scale);
                    let mut sends = Vec::new();
                    let now = Instant::now();
                    let time = |seconds| now + Duration::from_secs(seconds);
                    assert_eq!(fixture.frame(&mut modal, 10, 1, vec![], &[], true, None), None);
                    assert_eq!(fixture.frame(&mut modal, 11, 1, vec![], &[Press::B], true, None), Some(ConflictAction::Cancel));
                    let previous_cancel = fixture.cancel_rect.expect("original painted Cancel").center();
                    let session = modal.session.as_mut().unwrap();
                    assert!(session.request_original_held_cancel(&mut state, now, |scope| { sends.push(scope); true }));
                    assert_eq!(session.hold_cancel, Some(now));
                    session.observe_held_cancel_timeout(&state, time(14), 12);
                    assert_eq!(session.cancel_label(), t!("Cancelling…"));
                    assert!(!session.control_enabled(cancel));
                    assert_eq!(fixture.frame(&mut modal, 12, 1, vec![], &[Press::B], true, None), None);
                    let pointer = |at, pressed| vec![
                        egui::Event::PointerMoved(at),
                        egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary,
                            pressed, modifiers: egui::Modifiers::NONE },
                    ];
                    assert!(fixture.cancel_rect.is_none(), "pending footer has no usable mouse hit");
                    assert_eq!(fixture.frame(&mut modal, 13, 1, pointer(previous_cancel, true), &[], true, None), None);
                    modal.session.as_mut().unwrap().observe_held_cancel_timeout(&state, time(15), 14);
                    assert_eq!(modal.session.as_ref().unwrap().cancel_label(), t!("Back"));
                    assert_eq!(modal.session.as_ref().unwrap().footer_controls(), [cancel]);
                    assert_eq!(fixture.frame(&mut modal, 14, 1, pointer(previous_cancel, false), &[], true, None),
                        None, "a pre-timeout pointer contact must not activate the replacement");
                    let neutral = fixture.frame(&mut modal, 15, 1, vec![], &[], true, None);
                    assert_eq!(neutral, None);
                    assert_eq!(modal.session.as_ref().unwrap().focused_control(), cancel);
                    let rect = fixture.cancel_rect.expect("actual measured Back button");
                    assert!(rect.is_positive());
                    let (frame, chosen) = match input {
                        0 => (16, fixture.frame(&mut modal, 16, 1, vec![], &[Press::B], true, None)),
                        1 => (16, fixture.frame(&mut modal, 16, 1,
                            vec![raw_review_key(egui::Key::Escape, true)], &[], true, None)),
                        _ => {
                            assert_eq!(fixture.frame(&mut modal, 16, 1, pointer(rect.center(), true), &[], true, None), None);
                            (17, fixture.frame(&mut modal, 17, 1, pointer(rect.center(), false), &[], true, None))
                        }
                    };
                    assert_eq!(chosen, Some(ConflictAction::Cancel), "{lang:?}, {scale}, modality {input}");
                    // This is the production dispatch path for the timed-out
                    // Cancel affordance. Keep the actor's exact pending fact.
                    let dismissed = modal.background_timed_out_cancel(&state, time(16), frame).expect("foreground only");
                    assert_eq!(dismissed.hold_cancel, Some(now));
                    assert!(dismissed.watch.is_none());
                    assert_eq!(sends, [scope]);
                    assert_eq!(state.launch_outcome, Some(client::LaunchOutcome::HeldCloudReview));
                    assert_eq!(state.cloud_hold_cancel_rejected, None);
                    assert!(current_held_review(&state, scope).is_some());
                    assert!(modal.session.is_none() && modal.is_open());
                    assert!(modal.hides_background_held_cancel(scope, &report));
                    assert_eq!(modal.background_held_receipt(&state, scope, &report), Some(BackgroundHeldReceipt::Waiting));
                    assert!(modal.background_timed_out_cancel(&state, time(22), frame).is_none());
                    assert!(!modal.begin_sync(frame), "same-frame input remains fenced");
                    assert!(modal.is_open());
                    assert!(!modal.begin_sync(frame + 1));
                    assert!(!modal.is_open(), "no sticky modal after local dismissal");
                    assert_eq!(sends.len(), 1);
                }
            }
        }
    }

    #[test]
    fn w53_m34d_background_cancel_rejects_stale_ownership_and_waits_for_exact_receipts() {
        use client::{Event, LaunchOutcome};
        use std::time::{Instant, Duration};
        let now = Instant::now();
        let after = now + Duration::from_secs(16);
        let enter_wait = |modal: &mut ReviewModal, state: &mut client::State, scope| {
            let session = modal.session.as_mut().unwrap();
            assert!(session.request_original_held_cancel(state, now, |sent| { assert_eq!(sent, scope); true }));
            session.observe_held_cancel_timeout(state, after, 12);
        };
        for stale in ["login", "owner", "turn", "report", "offline"] {
            let (mut modal, mut state, scope, _) = cloud_held_timeout_fixture();
            enter_wait(&mut modal, &mut state, scope);
            match stale {
                "login" => state.launch_epoch += 1,
                "owner" => state.steam_id += 1,
                "turn" => state.launch_scope = Some(client::LaunchScope { turn: scope.turn + 1, ..scope }),
                "report" => {
                    let other = sample_report(true);
                    state.cloud_review_origins.insert(scope.app_id, (other.review.clone().unwrap(), Some(scope)));
                    state.cloud.insert(scope.app_id, other);
                }
                _ => state.apply(&Event::Link(client::Link::Offline)),
            }
            // Even a previously painted Back can no longer close an old
            // review as this caller. The refresh must disarm the affordance.
            assert!(modal.background_timed_out_cancel(&state, after, 13).is_none(), "{stale}");
            let session = modal.session.as_mut().unwrap();
            session.observe_held_cancel_timeout(&state, after, 13);
            assert!(!session.held_cancel_background_ready());
            assert_eq!(session.hold_cancel, Some(now), "unconfirmed fact not rewritten by stale UI");
        }

        for rejected in [false, true] {
            let (mut modal, mut state, scope, report) = cloud_held_timeout_fixture();
            enter_wait(&mut modal, &mut state, scope);
            let dismissed = modal.background_timed_out_cancel(&state, after, 13).unwrap();
            assert_eq!(dismissed.hold_cancel, Some(now));
            let old = client::LaunchScope { turn: scope.turn - 1, ..scope };
            state.apply(&Event::CloudHoldCancelRejected { scope: old, reason: "stale".into() });
            state.apply(&Event::LaunchScoped { scope: old, outcome: LaunchOutcome::Cancelled });
            assert_eq!(modal.background_held_receipt(&state, scope, &report), Some(BackgroundHeldReceipt::Waiting));
            assert!(modal.hides_background_held_cancel(scope, &report));
            let different = sample_report(true);
            assert!(!modal.hides_background_held_cancel(scope, &different), "a different review capability is independent");
            if rejected {
                state.apply(&Event::CloudHoldCancelRejected { scope, reason: "fixture rejection".into() });
                assert_eq!(modal.background_held_receipt(&state, scope, &report), Some(BackgroundHeldReceipt::Rejected));
                assert!(modal.accept_background_held_rejection(&state, scope, &report));
                assert!(!modal.hides_background_held_cancel(scope, &report));
                assert_eq!(state.launch_outcome, Some(LaunchOutcome::HeldCloudReview));
                assert_eq!(state.cloud_hold_cancel_rejected, Some(scope));
                assert!(current_held_review(&state, scope).is_some(), "the conflict was not discarded");
            } else {
                state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Cancelled });
                assert_eq!(modal.background_held_receipt(&state, scope, &report), Some(BackgroundHeldReceipt::Terminal));
                assert!(!modal.accept_background_held_rejection(&state, scope, &report));
                assert!(modal.hides_background_held_cancel(scope, &report), "terminal tombstone prevents a stale snapshot");
            }
            let next = client::LaunchScope { turn: scope.turn + 1, ..scope };
            state.launch_scope = Some(next);
            state.launch_outcome = Some(LaunchOutcome::HeldCloudReview);
            state.cloud.insert(next.app_id, different.clone());
            state.cloud_review_origins.insert(next.app_id, (different.review.clone().unwrap(), Some(next)));
            assert!(!modal.hides_background_held_cancel(next, &different));
            assert_eq!(modal.background_held_receipt(&state, next, &different), None);
            modal.sync_launch_hold(next.owner, Some((next.app_id, "fixture/game".into(), different,
                client::LaunchArgs::user(String::new()), DriveLocation::Internal)), 21);
            let next_view = modal.session.as_mut().unwrap();
            next_view.origin = Some(next);
            next_view.login_epoch = next.login_epoch;
            assert_eq!(next_view.held_cancel_scope(&state), Some(next));
            assert_eq!(next_view.hold_cancel, None, "new turn remains a genuine independent review");
            state.launch_epoch += 1;
            modal.prune_background_held_cancel(&state);
            assert!(modal.background_held_cancel.is_none());
        }
    }

    #[test]
    fn cloud_root_raw_enter_obeys_painted_focus_and_back_veto() {
        use egui::Key::{Enter, Escape, Space};
        use ReviewControl::Continue;
        use ConflictAction::{Cancel, KeepLocalUpload};
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.5] {
                    let mut modal = inert_launch_review();
                    let mut fixture = RawReviewFixture::new(scale);
                    assert_eq!(fixture.frame(&mut modal, 10, 1, vec![], &[], true, None), None);
                    stage_root_review_source(&mut modal);
                    assert_eq!(fixture.frame(&mut modal, 11, 1, vec![raw_review_key(Enter, true)],
                        &[], false, None), None, "not painted");
                    assert_eq!(fixture.frame(&mut modal, 12, 1,
                        vec![raw_review_key(Enter, false), raw_review_key(Space, true)],
                        &[], true, None), None, "a generic keyboard A is not Enter");
                    assert_eq!(fixture.frame(&mut modal, 13, 1, vec![raw_review_key(Enter, true)],
                        &[], true, None), Some(KeepLocalUpload), "fresh Enter on painted Continue");

                    let mut modal = inert_launch_review();
                    let mut fixture = RawReviewFixture::new(scale);
                    assert_eq!(fixture.frame(&mut modal, 10, 1, vec![], &[], true, None), None);
                    stage_root_review_source(&mut modal);
                    let both = vec![raw_review_key(Enter, true), raw_review_key(Escape, true)];
                    let result = fixture.frame(&mut modal, 11, 1, both, &[], true, Some(Continue));
                    assert_eq!(inert_request_sink(&modal, result), [Cancel]);
                    assert!(modal.session.as_ref().unwrap().selected_source().is_none());
                }
            });
        }
    }

    #[test]
    fn cloud_root_repeat_and_stale_turn_do_not_cross_launch_stages() {
        use egui::Key::{Enter, Escape};
        use ConflictAction::Cancel;
        let mut modal = inert_launch_review();
        let mut fixture = RawReviewFixture::new(1.0);
        assert_eq!(fixture.frame(&mut modal, 10, 1, vec![], &[], true, None), None);
        stage_root_review_source(&mut modal);
        assert_eq!(fixture.frame(&mut modal, 11, 2, vec![raw_review_key(Enter, true)], &[],
            true, None), None, "new visit retires even a fresh old-scope batch");
        let mut replacement = sample_report(true);
        replacement.app_id = 441;
        modal.open_manual(1, 441, "synthetic/other-copy".into(), replacement, DriveLocation::Internal, 12);
        assert_eq!(fixture.frame(&mut modal, 12, 3,
            vec![raw_review_key(Enter, true), raw_review_key(Escape, true)],
            &[], true, None), None, "neither repeat nor a fresh Back can select a replacement on first paint");
        assert_eq!(fixture.frame(&mut modal, 13, 3,
            vec![raw_review_key(Enter, true), raw_review_key(Escape, true)],
            &[], true, None), None, "held keys cannot acquire the new scope");
        assert_eq!(fixture.frame(&mut modal, 14, 3,
            vec![raw_review_key(Enter, false), raw_review_key(Escape, false)],
            &[Press::B], true, None), Some(Cancel));

        for (playing, launching) in [(Some(440), None), (None, Some(440))] {
            let mut modal = inert_launch_review();
            let mut fixture = RawReviewFixture::new(1.5);
            assert_eq!(fixture.frame(&mut modal, 10, 1, vec![raw_review_key(Enter, true)], &[],
                true, None), None);
            modal.revalidate(11, 1, true, |_| false, playing, launching, |_| None);
            assert!(modal.session.is_none());
            assert_eq!(fixture.frame(&mut modal, 11, 1, vec![raw_review_key(Enter, true)], &[],
                true, None), None);
        }
    }

    #[test]
    fn w52_m24m_clipped_owned_review_back_vetoes_a_but_reentry_does_not_take_old_back() {
        use ConflictAction::{Cancel, KeepLocalUpload};
        use ReviewControl::{Action, Continue};
        let mut modal = inert_launch_review();
        let s = modal.session.as_mut().unwrap();
        let (owner, epoch) = (s.owner, s.login_epoch);
        let painted = [Continue, Action(Cancel)];
        let batch = [(Press::A, false), (Press::B, false)];
        s.observe_presentation(10, true);
        s.observe_input_scope(10, 1, owner, epoch);
        assert_eq!(s.route_review_press_in_presentation(&batch, 10, s.armed(10), false,
            ReviewPresentation::Logical(Some(&painted)), || {}), None);
        s.observe_presentation(11, true);
        s.click_control(Action(KeepLocalUpload), 11);
        s.set_focus(Continue);
        assert_eq!(s.selected_source(), Some(KeepLocalUpload));
        s.observe_presentation(12, true);
        let owned_back = s.armed(12);
        s.reset_controls(12); // layout clips after the foreground/owner checks
        assert_eq!(s.route_review_press_in_presentation(&[(Press::A, false), (Press::B, true)], 12, owned_back, false,
            ReviewPresentation::Logical(None), || {}), None);
        assert_eq!(s.route_review_press_in_presentation(&batch, 12, owned_back, false,
            ReviewPresentation::Logical(None), || {}), Some(Cancel));
        assert_eq!(s.focused_control(), Action(Cancel));
        assert!(s.selected_source().is_none());
        s.observe_presentation(13, false); // another surface owns input
        assert!(s.observe_presentation(14, true));
        assert!(s.observe_input_scope(14, 2, owner, epoch));
        assert_eq!(s.route_review_press_in_presentation(&batch, 14, s.armed(14), false,
            ReviewPresentation::Logical(Some(&painted)), || {}), None);
    }

    #[test]
    fn w52_m24m_same_token_new_rows_revoke_unreleased_source_contact() {
        use ConflictAction::{Cancel, KeepLocalUpload, UseCloudWithBackup};
        use ReviewControl::Action;
        for (choice, count_changes) in [(Action(KeepLocalUpload), false), (Action(UseCloudWithBackup), true)] {
            let mut modal = inert_launch_review();
            let s = modal.session.as_mut().unwrap();
            let prior = s.report.clone();
            let mut fresh = prior.clone();
            if count_changes {
                fresh.conflicts.pop();
                fresh.files.pop();
            } else {
                fresh.conflicts[0].local_time += 1;
            }
            assert!(report_ready(&fresh) && !same_live_report(&prior, &fresh));
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 500.0));
            let target = Rect::from_center_size(screen.center(), vec2(160.0, 44.0));
            let identity = s.presentation_identity(0, s.owner, s.login_epoch, screen, 1.0, true);
            let old_id = s.pointer_control_id(identity, choice, target);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut render = |s: &ReviewSession, frame: u32, event| {
                let mut clicked = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                    time: Some(f64::from(frame) / 60.0), events: event, ..Default::default()
                }, |ui| {
                    clicked = ui.interact(target, s.pointer_control_id(identity, choice, target),
                        Sense::click()).clicked();
                });
                textures.finish(&mut out);
                clicked
            };
            let at = target.center();
            let edge = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE };
            render(s, 1, vec![egui::Event::PointerMoved(at)]);
            assert!(!render(s, 2, vec![edge(true)]));
            s.replace_presented_report(fresh, 10);
            assert_ne!(old_id, s.pointer_control_id(identity, choice, target));
            assert!(!render(s, 3, vec![edge(false)]));
            assert_eq!(s.focused_control(), Action(Cancel));
            assert!(s.selected_source().is_none());
            assert!(s.admits_dispatch(KeepLocalUpload, s.owner, true, Some(&s.report)));
            assert!(!s.admits_dispatch(KeepLocalUpload, s.owner, true, Some(&prior)));
        }
    }

    #[test]
    fn w52_m24m_title_and_error_tail_remain_readable_at_expanded_text_sizes() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 680.0));
        let inner = view.shrink(30.0);
        let title = format!("{} END_GAME", "Synthetic comparison title ".repeat(16));
        let note = format!("First line\n{}\nEND_REASON", "Synthetic check-only explanation ".repeat(48));
        for scale in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut note_tail_seen = false;
            let mut footer = None;
            let mut initial_tail = None;
            let mut frame = 0u32;
            let mut frame_limit = 1u32;
            // Each physical press starts an animated scroll. Paint one idle pass after the
            // animation, then another with the settled offset used to lay out the content.
            // Don't keep retargeting the animation on every repaint.
            let frame_dt = f64::from(egui::style::ScrollAnimation::default().duration.max) + 1.0 / 60.0;
            while frame < frame_limit {
                let mut reading = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true,
                    time: Some(f64::from(frame) * frame_dt), ..Default::default() }, |ui| {
                    let header = ReviewGameName::measure(ui.painter(), &title, inner.width(), 1.0, scale);
                    assert!(header.galley.elided);
                    let body = review_body_scroll(inner, inner.top() + header.header_h, 575.0, 16.0,
                        25.0, 50.0, header.galley.elided);
                    let strip = body.source_strip.expect("full heading uses the reading surface even if short rows fit");
                    assert_eq!(*footer.get_or_insert(strip), strip);
                    assert!(body.reading.bottom() < strip.top());
                    reading = body.reading;
                    review_scroller(ui, reading, Id::new("m24m-full-note"),
                        if frame % 3 == 1 { 2 } else { 0 }, 0, 1.0, |ui| {
                            let width = ui.available_width();
                            let head = header.full_reading(ui.painter(), width, scale, Color32::WHITE).unwrap();
                            let problem = review_wrapped(ui.painter(), &note, w::font(15.5 * scale),
                                Color32::YELLOW, width - 26.0);
                            assert!(!head.elided && !problem.elided);
                            assert_eq!(head.job.text, title);
                            assert_eq!(problem.job.text, note);
                            let note_y = head.size().y + 8.0;
                            // The production comparison follows this block after its real
                            // clearance. Do not pin the sentinel to the scroll extent.
                            let block_h = note_y + compact_review_note_height(&problem, 1.0);
                            let (_, r) = ui.allocate_space(vec2(width, block_h));
                            // The number of inputs comes from the real wrapped content and the
                            // actual clip (including any width reflow when the scrollbar appears).
                            let travel = (r.height() - ui.clip_rect().height()).max(0.0);
                            let presses = (travel / (2.0 * 34.0)).ceil() as u32 + 1;
                            frame_limit = frame_limit.max(1 + 3 * presses);
                            if frame == 0 {
                                assert!(r.top() + note_y + problem.size().y > reading.bottom(),
                                    "the final row starts below the viewport");
                            }
                            ui.painter().galley(r.min, head, Color32::WHITE);
                            paint_review_note(ui.painter(), r.min + vec2(0.0, note_y), 1.0, "!", problem, Color32::YELLOW);
                        });
                });
                textures.finish(&mut out);
                for shape in &out.shapes {
                    if let egui::Shape::Text(text) = &shape.shape
                        && text.galley.job.text == note
                    {
                        let row = text.galley.rows.last().expect("note has a final row");
                        let tail = row.visuals.mesh_bounds.translate(row.pos.to_vec2() + text.pos.to_vec2());
                        assert!(tail.is_positive(), "the final marker must produce actual glyphs");
                        assert!(reading.contains_rect(shape.clip_rect), "do not draw into the source or footer");
                        let start = *initial_tail.get_or_insert(tail);
                        if frame == 0 {
                            assert!(tail.bottom() > shape.clip_rect.bottom(), "final ink must start clipped");
                        }
                        note_tail_seen |= frame > 0 && tail.top() < start.top()
                            && shape.clip_rect.contains_rect(tail);
                    }
                }
                if note_tail_seen { break; }
                frame += 1;
            }
            assert!(note_tail_seen, "long error tail can enter viewport at text scale {scale}");
        }
    }

    #[test]
    fn w12_report_origin_requires_same_token_and_login() {
        let report = sample_report(true);
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&client::Event::Link(client::Link::Online));
        let origin = client::LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 11, phase: client::LaunchPhase::Cloud };
        state.cloud.insert(440, report.clone());
        state.cloud_review_origins.insert(440, (report.review.clone().unwrap(), Some(origin)));
        assert_eq!(verified_origin(&state, &report), Some(Some(origin)));
        assert_eq!(verified_origin(&state, &sample_report(true)), None);
        state.launch_epoch = 10;
        assert_eq!(verified_origin(&state, &report), None);
    }

    #[test]
    fn w52_m28e_sub_kb_unknown_shortage_and_same_timestamp_sizes_keep_labels_and_cancel() {
        use ConflictAction::*;
        use ReviewControl::*;
        use model::RestoreSpace::{Measured, Unknown};

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            // 1) Sub-1KB same-timestamp different sizes remain exact bytes without rounding loss.
            let ts = 1_767_225_600u64;
            let mut sub_kb = CloudReport {
                app_id: 440,
                finished: ts + 10,
                review: Some(Arc::new(())),
                conflicts: vec![CloudConflict {
                    name: "存档目录/小于1KB测试存档/slot_01.sav".into(),
                    local_time: ts,
                    cloud_time: ts,
                    local_size: 512,
                    cloud_size: 768,
                }],
                files: vec![CloudFile {
                    raw: "存档目录/小于1KB测试存档/slot_01.sav".into(),
                    name: "存档目录/小于1KB测试存档/slot_01.sav".into(),
                    size: 768,
                    size_reported: true,
                    time: ts,
                }],
                ..Default::default()
            };
            sub_kb.bind_restore_space(Measured { required: 512, available: 256 });
            let summary = ConflictSummary::from_report(&sub_kb, DriveLocation::SdCard);
            assert_eq!(summary.size_labels(), ("512 B".to_owned(), "768 B".to_owned()));
            let (cloud_row, local_row) = review_file_version_labels(&sub_kb.conflicts[0], sub_kb.files.first());
            assert!(cloud_row.ends_with("768 B") && local_row.ends_with("512 B"));
            assert_ne!(cloud_row, local_row);
            let (icon, shortage_msg, warn) = restore_space_notice(sub_kb.restore_space());
            assert!(icon == icons::WARNING && warn);
            assert!(shortage_msg.contains("512 B") && shortage_msg.contains("256 B"));

            // Sub-1KB shortage disables cloud restore, keeps Cancel default focus and read-only recheck.
            let session = ReviewSession::open(7, 440, PathBuf::from("fixture/sd"), sub_kb.clone(), None, DriveLocation::SdCard, 10);
            assert_eq!(session.focused_control(), Action(Cancel));
            assert!(!session.can_apply(UseCloudWithBackup));
            assert!(session.can_apply(KeepLocalUpload));
            assert!(session.can_apply(CheckAgain));
            assert!(!session.control_enabled(Continue));

            // 2) Same-timestamp >=1KB files whose rounded KB collide stay visibly distinct, and
            // close-byte space shortages never render contradictory "1.0 KB / 1.0 KB".
            let mut same_ts_kb = CloudReport {
                app_id: 440,
                finished: ts + 20,
                review: Some(Arc::new(())),
                conflicts: vec![CloudConflict {
                    name: "合成中文超长存档路径/主线剧情章节与多周目进度备份/自动保存槽位_01.sav".into(),
                    local_time: ts,
                    cloud_time: ts,
                    local_size: 1_024,
                    cloud_size: 1_050,
                }],
                files: vec![CloudFile {
                    raw: "合成中文超长存档路径/主线剧情章节与多周目进度备份/自动保存槽位_01.sav".into(),
                    name: "合成中文超长存档路径/主线剧情章节与多周目进度备份/自动保存槽位_01.sav".into(),
                    size: 1_050,
                    size_reported: true,
                    time: ts,
                }],
                ..Default::default()
            };
            same_ts_kb.bind_restore_space(Measured { required: 1_040, available: 1_025 });
            let kb_summary = ConflictSummary::from_report(&same_ts_kb, DriveLocation::Internal);
            let (local_total, cloud_total) = kb_summary.size_labels();
            assert_ne!(local_total, cloud_total);
            assert!(local_total.contains("1024 B") && cloud_total.contains("1050 B"));
            let (cloud_line, local_line) = review_file_version_labels(&same_ts_kb.conflicts[0], same_ts_kb.files.first());
            assert_ne!(cloud_line, local_line);
            assert!(cloud_line.contains("1050 B") && local_line.contains("1024 B"));
            let (_, tight_shortage, tight_warn) = restore_space_notice(same_ts_kb.restore_space());
            assert!(tight_warn && tight_shortage.contains("1040 B") && tight_shortage.contains("1025 B"));

            // 3) Unknown total size and missing/Unknown restore space keep explicit degraded notices
            // without inventing zeros or auto-selecting.
            let mut unknown = same_ts_kb.clone();
            unknown.files[0].size_reported = false;
            unknown.files[0].size = 0;
            unknown.conflicts[0].cloud_size = 0;
            unknown.restore_receipt = None;
            let unk_summary = ConflictSummary::from_report(&unknown, DriveLocation::Internal);
            assert_eq!(unk_summary.size_labels(), (ui::bytes(1_024), "\u{2014}".to_owned()));
            for missing in [None, Some(Unknown)] {
                // Keep the remote size *verified*: it is the local target reading
                // that is absent, not the remote file or its metadata.
                let mut remote = same_ts_kb.clone();
                remote.restore_receipt = None;
                if let Some(space) = missing { remote.bind_restore_space(space); }
                let source = ReviewSession::open(7, 440, PathBuf::from("fixture/sd"),
                    remote, None, DriveLocation::SdCard, 10);
                assert!(source.can_apply(CheckAgain));
                assert!(source.can_apply(UseCloudWithBackup) && source.can_apply(KeepLocalUpload));
                assert_eq!(source.focused_control(), Action(Cancel));
                assert!(!source.control_enabled(Continue));
                let (u_icon, u_msg, u_warn) = restore_space_notice(missing);
                assert!(u_icon == icons::WARNING && u_warn && u_msg == t!("Free space is unknown"));
            }

            // 4) Chinese long text at 100% and 150% scale (both side-by-side and stacked):
            // Local/Cloud labels, disambiguated sizes, and degraded notices wrap without elision or overlap.
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let theme = ui::Theme::daylight();
            for (view_w, view_h, scale, text_factor, expect_stacked) in [
                (1280.0_f32, 800.0_f32, 1.0_f32, 1.0_f32, false),
                (1280.0_f32, 800.0_f32, 1.5_f32, 1.0_f32, false),
                (760.0_f32, 720.0_f32, 1.0_f32, 1.5_f32, true),
            ] {
                let text_s = scale * text_factor;
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(view_w, view_h));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let width = cloud_review_width(screen.width(), 28.0 * scale, scale) - 56.0 * scale;
                    let gap = 16.0 * scale;
                    let stacked = stack_review_comparison(width, gap, text_s);
                    assert_eq!(stacked, expect_stacked);
                    let card_w = if stacked { width } else { (width - gap) / 2.0 };
                    let local_rows = [
                        (t!("Files"), file_count_label(kb_summary.local_file_count)),
                        (t!("Modified"), timestamp_label(kb_summary.local_latest_time)),
                        (t!("Total size"), local_total.clone()),
                        (t!("Drive location"), kb_summary.drive.label().to_string()),
                    ];
                    let cloud_rows = [
                        (t!("Files"), file_count_label(kb_summary.cloud_file_count)),
                        (t!("Modified"), timestamp_label(kb_summary.cloud_latest_time)),
                        (t!("Total size"), cloud_total.clone()),
                        (t!("Storage"), t!("Steam Cloud").to_string()),
                    ];
                    let cloud_card = ReviewMetaCard::measure(ui.painter(), &theme, scale, text_s, card_w, t!("Cloud saves"), &cloud_rows);
                    let local_card = ReviewMetaCard::measure(ui.painter(), &theme, scale, text_s, card_w, t!("Local saves"), &local_rows);
                    let (cr, lr) = reading_comparison_cards(card_w, gap, cloud_card.height, local_card.height, stacked);
                    assert!(!cr.intersect(lr).is_positive());
                    let note = review_wrapped(ui.painter(), &tight_shortage, w::font(15.5 * text_s), theme.away, width - 26.0 * scale);
                    assert!(!note.elided);
                    let note_top = lr.bottom() + 8.0 * scale;
                    let prefix_h = note_top + note.size().y.max(20.0 * scale) + 12.0 * scale;
                    let (_, prefix) = ui.allocate_space(vec2(width, prefix_h));
                    let offset = prefix.min.to_vec2();
                    cloud_card.paint(ui.painter(), &theme, scale, true, cr.translate(offset), icons::CLOUD_CHECK, theme.away);
                    local_card.paint(ui.painter(), &theme, scale, true, lr.translate(offset), icons::DESKTOP, theme.accent);
                    paint_review_note(ui.painter(), prefix.min + vec2(0.0, note_top), scale, icons::WARNING, note, theme.away);
                    paint_conflict_content(ui, &same_ts_kb, &mut ReviewReading::default(), text_s, Color32::WHITE, Color32::GRAY, theme.accent);
                });
                textures.finish(&mut out);
                let has_text = |needle: &str| out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if !text.galley.elided && text.galley.job.text.as_str() == needle));
                assert!(has_text(t!("Cloud saves")) && has_text(t!("Local saves")));
                assert!(has_text(&local_total) && has_text(&cloud_total));
                assert!(has_text(&cloud_line) && has_text(&local_line));
                assert!(has_text(&tight_shortage));
            }
        });
    }


    #[test]
    fn m43f_cloud_cancelled_touch_cannot_spend_a_reviewed_source() {
        use ConflictAction::{KeepLocalUpload, UseCloudWithBackup};
        use egui::{Event, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        use ReviewControl::{Action, Continue};

        for source in [KeepLocalUpload, UseCloudWithBackup] {
            for late_up in [false, true] {
                let report = sample_report(true);
                let mut s = ReviewSession::open(7, report.app_id, PathBuf::from("fixture/copy"),
                    report.clone(), None, DriveLocation::Internal, 10);
                assert_eq!(s.click_control(Action(source), 11), None);
                assert_eq!(s.selected_source(), Some(source));
                s.set_focus(Continue);

                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
                let rect = Rect::from_center_size(screen.center(), vec2(140.0, 48.0));
                let p = rect.center();
                let edge = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE };
                let touch = |phase| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(2),
                    phase, pos: p, force: None };
                let mut requests = Vec::new();
                let mut pass = |s: &mut ReviewSession, n: u64, events: Vec<Event>| {
                    let mut chosen = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                        time: Some(n as f64 / 60.0), focused: true, events, ..Default::default()
                    }, |ui| {
                        let allowed = ui.input(|i| s.observe_pointer_projection(&i.raw.events));
                        let id = s.pointer_control_id(Id::new("m43f-cloud-continue"), Continue, rect);
                        let click = (allowed && s.control_enabled(Continue)
                            && ui.interact(rect, id, Sense::click()).clicked()).then_some(Continue);
                        chosen = apply_review_pointer(s, None, false, click, n);
                    });
                    textures.finish(&mut out);
                    if let Some(action) = chosen.filter(|&a| s.admits_dispatch(a, 7, true, Some(&report))) {
                        requests.push(action);
                    }
                    chosen
                };
                assert_eq!(pass(&mut s, 12, vec![Event::PointerMoved(p)]), None);
                assert_eq!(pass(&mut s, 13, vec![touch(TouchPhase::Start), edge(true)]), None);
                let mut abort = vec![touch(TouchPhase::Cancel)];
                if !late_up { abort.extend([edge(false), Event::PointerGone]); }
                assert_eq!(pass(&mut s, 14, abort), None, "cancel is not a release");
                if late_up {
                    assert_eq!(pass(&mut s, 15, vec![edge(false), Event::PointerGone]), None,
                        "late compatible up still belongs to the cancelled contact");
                }
                assert_eq!(s.selected_source(), Some(source), "a lost touch is not modal Back");
                assert_eq!(pass(&mut s, 16, vec![Event::PointerMoved(p)]), None);
                assert_eq!(pass(&mut s, 17, vec![touch(TouchPhase::Start), edge(true)]), None);
                assert_eq!(pass(&mut s, 18, vec![touch(TouchPhase::End), edge(false), Event::PointerGone]),
                    Some(source), "an independent fresh tap still confirms the reviewed source");
                assert_eq!(pass(&mut s, 19, vec![]), None);
                assert_eq!(requests, [source]);
            }
        }
    }

    #[test]
    fn w53_m42d_projected_sources_require_new_consent_after_version_or_capacity_change() {
        use ConflictAction::*;
        use ReviewControl::{Action, Continue};
        use model::RestoreSpace::Measured;

        // Neither version renewal needs a new path, size or opaque review
        // token. A capacity-only refresh can arrive on precisely that token.
        for (lang, width, text_s) in [
            (i18n::Lang::French, 960.0, 1.5),
            (i18n::Lang::SimplifiedChinese, 760.0, 1.5),
        ] {
            crate::builtin::with_language(lang, || {
                for choice in [UseCloudWithBackup, KeepLocalUpload] {
                    for change in 0..5 {
                        let mut old = w46_compare_fixture();
                        let original_space = Measured { required: 8_192, available: 65_536 };
                        old.bind_restore_space(original_space);
                        let mut next = old.clone();
                        match change {
                            0 => next.conflicts[0].local_time += 1,
                            1 => {
                                next.conflicts[0].cloud_time += 1;
                                next.files[0].time += 1;
                            }
                            2 => next.bind_restore_space(Measured { required: 12_288, available: 65_536 }),
                            3 => {
                                // Equal measurements on separate reviews must come from separate
                                // observations. An old receipt cannot follow an opaque renewal.
                                next.review = Some(Arc::new(()));
                                assert_eq!(next.restore_space(), None);
                                next.bind_restore_space(original_space);
                            }
                            // Same review and required bytes, with a material available-space
                            // change that leaves both versions eligible once reviewed afresh.
                            4 => next.bind_restore_space(Measured { required: 8_192, available: 49_152 }),
                            _ => unreachable!(),
                        }
                        assert!(report_ready(&old) && report_ready(&next));
                        assert_eq!(same_live_report(&old, &next), matches!(change, 2 | 4));
                        if matches!(change, 3 | 4) {
                            assert!(same_review_rows(&old, &next));
                        }
                        if change == 3 {
                            assert_eq!(old.restore_space(), next.restore_space());
                        }
                        if change == 4 {
                            assert_eq!(next.restore_space(),
                                Some(Measured { required: 8_192, available: 49_152 }));
                        }

                        let mut modal = ReviewModal::default();
                        let dir = PathBuf::from("fixture/install");
                        modal.open_manual(7, 440, dir.clone(), old.clone(), DriveLocation::Internal, 10);
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        ui::install_fonts(&ctx);

                        // Exercise the real compact reading, measured translated footer,
                        // painted target admission, pointer identity and press router.
                        // No app, account, file read or cloud transport is involved.
                        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 850.0));
                        let theme = ui::Theme::daylight();
                        let cancel = Action(Cancel);
                        let source = Action(choice);
                        let mut pass = |modal: &mut ReviewModal, frame: u64,
                                        events: Vec<egui::Event>, presses: &[(Press, bool)]| {
                            let mut shot = None;
                            let mut output = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(screen), focused: true, time: Some(frame as f64 / 10.0),
                                events, ..Default::default()
                            }, |ui| {
                                let Some(session) = modal.session.as_mut() else { return };
                                let inner = screen.shrink(32.0);
                                let labels: Vec<_> = session.footer_controls().into_iter()
                                    .map(|control| (control, if control == cancel { session.cancel_label() }
                                        else { control.label() })).collect();
                                let (buttons, height, restricted) = fit_review_footer(
                                    ui, &labels, inner.width(), 1.0, text_s, true, 240.0, 240.0);
                                let offset = vec2(inner.left(), inner.bottom() - height - 8.0);
                                let body = review_body(inner, inner.top() + 66.0, offset.y - 40.0,
                                    12.0, 1_500.0, 60.0);
                                let Some(strip) = body.source_strip else { return };
                                let cloud = Rect::from_min_max(strip.min, pos2(strip.center().x - 8.0, strip.bottom()));
                                let local = Rect::from_min_max(pos2(strip.center().x + 8.0, strip.top()), strip.max);
                                let targets = painted_review_targets(session,
                                    [(UseCloudWithBackup, cloud), (KeepLocalUpload, local)],
                                    strip, &buttons, offset, inner, !restricted);
                                let recovered = session.reconcile_painted_focus(&targets);
                                let ready = session.armed(frame) && !restricted && !recovered;
                                let identity = session.presentation_identity(0, session.owner,
                                    session.login_epoch, inner, 1.0, true);
                                let painted = ReviewPresentation::Painted(&targets);
                                let reading = session.reading_id();
                                review_scroller(ui, body.reading, reading, 0, 0, 1.0, |ui| {
                                    session.reading.reflow(true, ui.available_width(), text_s, 0.0);
                                    paint_conflict_content(ui, &session.report, &mut session.reading,
                                        text_s, theme.text, theme.text_dim, theme.accent);
                                });
                                let mut clicked = None;
                                for (control, rect, title) in [(Action(UseCloudWithBackup), cloud, t!("Cloud saves")),
                                    (Action(KeepLocalUpload), local, t!("Local saves"))] {
                                    let galley = review_wrapped(ui.painter(), title, w::font(17.0 * text_s),
                                        theme.text, rect.width() - 28.0);
                                    ui.painter().galley(rect.min + vec2(14.0, 8.0), galley, theme.text);
                                    if ready && painted.contains(control) && ui.interact(rect,
                                        session.pointer_control_id(identity, control, rect), Sense::click()).clicked() {
                                        clicked = Some(control);
                                    }
                                }
                                for button in &buttons {
                                    let rect = button.local.translate(offset);
                                    let enabled = painted.contains(button.control);
                                    let state = if !enabled { zoo::ZooButtonState::Disabled }
                                        else if session.focused_control() == button.control { zoo::ZooButtonState::Focused }
                                        else { zoo::ZooButtonState::Idle };
                                    if let Some(galley) = button.steam_label.clone() {
                                        paint_review_footer_button(ui.painter(), rect, galley, state, 1.0);
                                    }
                                    if ready && enabled && ui.interact(rect,
                                        session.pointer_control_id(identity, button.control, rect), Sense::click()).clicked() {
                                        clicked = Some(button.control);
                                    }
                                }
                                let hardware = session.route_review_press_in_presentation(presses, frame,
                                    session.armed(frame), ready, painted, || {});
                                let result = apply_review_pointer(session, hardware, !presses.is_empty(), clicked, frame);
                                shot = Some((targets, result, session.focused_control(), session.selected_source()));
                            });
                            textures.finish(&mut output);
                            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                                egui::Shape::Text(text) if text.galley.job.text == old.conflicts[0].name
                                    && !text.galley.elided)), "long multilingual path must remain painted");
                            shot.expect("production compact comparison")
                        };
                        let press = |p| [(p, false)];
                        let point = |targets: &[ReviewTarget], control| targets.iter()
                            .find(|(target, _)| *target == control).unwrap().1.center();

                        // Pad navigation takes the painted card, then an independent
                        // Down step to the measured Continue button. A stages only.
                        let first = pass(&mut modal, 11, vec![], &press(Press::Move(Dir::Up)));
                        assert!(is_source(match first.2 { Action(a) => a, Continue => Cancel }));
                        let mut frame = 12;
                        if first.2 != source {
                            let dir = if choice == UseCloudWithBackup { Dir::Left } else { Dir::Right };
                            let moved = pass(&mut modal, frame, vec![], &press(Press::Move(dir)));
                            assert_eq!(moved.2, source);
                            frame += 1;
                        }
                        let staged = pass(&mut modal, frame, vec![], &press(Press::A));
                        assert_eq!(staged.1, None);
                        assert_eq!(staged.3, Some(choice));
                        frame += 1;
                        let down = pass(&mut modal, frame, vec![], &press(Press::Move(Dir::Down)));
                        assert_eq!(down.2, Continue);
                        let held_control = if change == 3 { source } else { Continue };
                        let at = point(&down.0, held_control);
                        let touch = |phase| egui::Event::Touch {
                            device_id: egui::TouchDeviceId(1), id: egui::TouchId(2), phase, pos: at, force: None,
                        };
                        let edge = |pressed| egui::Event::PointerButton { pos: at,
                            button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
                        frame += 1;
                        let contact = pass(&mut modal, frame,
                            vec![touch(egui::TouchPhase::Start), egui::Event::PointerMoved(at), edge(true)], &[]);
                        assert_eq!(contact.1, None);
                        assert_eq!(contact.3, Some(choice));

                        // The old source must fail the production dispatch guard even
                        // before the next comparison is projected.
                        assert!(!modal.session.as_ref().unwrap().admits_dispatch(choice, 7, true, Some(&next)));
                        frame += 1;
                        modal.open_manual(7, 440, dir, next.clone(), DriveLocation::Internal, frame);
                        assert_eq!(modal.session.as_ref().unwrap().report.restore_space(),
                            next.restore_space());
                        let refreshed = pass(&mut modal, frame, vec![], &press(Press::A));
                        assert_eq!((refreshed.1, refreshed.2, refreshed.3), (None, cancel, None));
                        assert!(!refreshed.0.iter().any(|(control, _)| *control == Continue));
                        frame += 1;
                        let released = pass(&mut modal, frame,
                            vec![touch(egui::TouchPhase::End), edge(false), egui::Event::PointerGone], &[]);
                        assert_eq!((released.1, released.2, released.3), (None, cancel, None));
                        if change == 3 {
                            let bounds = |targets: &[ReviewTarget], control| targets.iter()
                                .find(|(target, _)| *target == control).unwrap().1;
                            assert_eq!(bounds(&contact.0, source), bounds(&released.0, source),
                                "identical source geometry must not hide a stale hit");
                            assert!(released.0.iter().any(|(control, _)| *control == cancel),
                                "the long comparison keeps a complete, actionable Cancel");
                        }
                        assert!(modal.session.as_ref().unwrap().admits_dispatch(choice, 7, true, Some(&next)));

                        frame += 1;
                        let repeat = pass(&mut modal, frame, vec![], &[(Press::A, true)]);
                        assert_eq!((repeat.1, repeat.2, repeat.3), (None, cancel, None));

                        // A fresh selection on the replacement is allowed.
                        // Back still vetoes A over the newly staged Continue.
                        frame += 1;
                        let fresh = pass(&mut modal, frame, vec![], &press(Press::Move(Dir::Up)));
                        if fresh.2 != source {
                            frame += 1;
                            let dir = if choice == UseCloudWithBackup { Dir::Left } else { Dir::Right };
                            let moved = pass(&mut modal, frame, vec![], &press(Press::Move(dir)));
                            assert_eq!(moved.2, source);
                        }
                        frame += 1;
                        let fresh = pass(&mut modal, frame, vec![], &press(Press::A));
                        assert_eq!(fresh.1, None);
                        assert_eq!(fresh.3, Some(choice));
                        frame += 1;
                        assert_eq!(pass(&mut modal, frame, vec![], &press(Press::Move(Dir::Down))).2, Continue);
                        frame += 1;
                        let back = pass(&mut modal, frame, vec![], &[(Press::A, false), (Press::B, false)]);
                        assert_eq!((back.1, back.2, back.3), (Some(Cancel), cancel, None));
                    }
                }
            });
        }
    }

    #[test]
    fn m44l_unmeasured_read_uses_current_owner_report_and_volume_only() {
        use ConflictAction::*;
        use model::RestoreSpace::{Measured, Unknown};
        for held in [false, true] {
            for space in [None, Some(Unknown)] {
                let mut report = sample_report(true);
                if let Some(space) = space { report.bind_restore_space(space); }
                let mut s = ReviewSession::open(7, 440, "fixture/copy".into(), report.clone(),
                    held.then(|| client::LaunchArgs::user(String::new())), DriveLocation::Internal, 10);
                s.login_epoch = 9;
                s.origin = held.then_some(client::LaunchScope { owner: 7, login_epoch: 9,
                    app_id: 440, turn: 5, phase: client::LaunchPhase::Cloud });
                let changed = sample_report(true); // Identical numeric rows do not prove the same copy/receipt.
                let mut stale = report.clone();
                stale.bind_restore_space(Measured { required: 100, available: 99 });
                assert!(s.admits_dispatch(CheckAgain, 7, true, Some(&report)));
                for (owner, online, latest) in [(8, true, Some(&report)), (7, false, Some(&report)),
                    (7, true, None), (7, true, Some(&changed)), (7, true, Some(&stale))] {
                    assert!(!s.admits_dispatch(CheckAgain, owner, online, latest));
                }
                // Only a read was added. The existing two-stage source/held launch gates are unchanged.
                assert!(s.can_apply(UseCloudWithBackup) && s.can_apply(KeepLocalUpload));
                assert_eq!(s.can_apply(PlayWithoutSyncing), held);
                assert_eq!(s.focused_control(), ReviewControl::Action(Cancel));
                assert!(!s.control_enabled(ReviewControl::Continue));
                s.begin_resolving(CheckAgain);
                assert_eq!(s.actions(), [Cancel]);
                assert!(!s.admits_dispatch(CheckAgain, 7, true, Some(&report)), "no second queued read");
            }
        }
    }

    #[test]
    fn m44l_held_and_manual_raw_enter_do_not_spend_a_capacity_reply() {
        use ConflictAction::*;
        use ReviewControl::{Action, Continue};
        use model::RestoreSpace::{Measured, Unknown};
        use egui::Key::Enter;
        for held in [false, true] {
            for free in [99, 100] {
                let mut old = sample_report(true);
                old.bind_restore_space(Unknown);
                let scope = held.then_some(client::LaunchScope { owner: 7, login_epoch: 9,
                    app_id: 440, turn: 5, phase: client::LaunchPhase::Cloud });
                let mut modal = ReviewModal::default();
                let mut s = ReviewSession::open(7, 440, "fixture/copy".into(), old.clone(),
                    held.then(|| client::LaunchArgs::user(String::new())), DriveLocation::Internal, 10);
                s.login_epoch = 9;
                s.origin = scope;
                modal.session = Some(s);
                let mut input = RawReviewFixture::new(1.0);
                assert_eq!(input.frame(&mut modal, 10, 1, vec![], &[], true, None), None);
                modal.session.as_mut().unwrap().set_focus(Action(CheckAgain));
                let mut reads = Vec::new(); // In-memory transport boundary; no sync, launch or file I/O.
                let request = input.frame(&mut modal, 11, 1, vec![raw_review_key(Enter, true)], &[], true, None);
                assert_eq!(request, Some(CheckAgain));
                let s = modal.session.as_mut().unwrap();
                assert!(s.admits_dispatch(CheckAgain, 7, true, Some(&old)));
                reads.push(request.unwrap());
                if held {
                    s.begin_resolving(CheckAgain); // Shared transition after the held actor accepts the read.
                } else {
                    s.record_manual_retry_enqueue(Some(41), std::time::Instant::now(), 11);
                }
                assert_eq!(s.actions(), [Cancel]);
                assert_eq!(input.frame(&mut modal, 12, 1, vec![raw_review_key(Enter, true)],
                    &[], true, Some(Action(CheckAgain))), None, "held key and old target cannot submit again");

                // The scoped actor returns a new capability. A material result is not consent.
                let mut next = sample_report(true);
                next.bind_restore_space(Measured { required: 100, available: free });
                let s = modal.session.as_mut().unwrap();
                s.manual_retry = None;
                s.replace_choice_report(scope, next.clone(), 13);
                assert_eq!(input.frame(&mut modal, 13, 1, vec![raw_review_key(Enter, true)],
                    &[], true, Some(Continue)), None);
                assert_eq!(input.frame(&mut modal, 14, 1, vec![raw_review_key(Enter, false)],
                    &[], true, None), None);
                let s = modal.session.as_mut().unwrap();
                assert_eq!(s.focused_control(), Action(Cancel));
                assert!(!s.control_enabled(Continue));
                assert_eq!(s.can_apply(CheckAgain), free < 100);
                assert_eq!(s.can_apply(UseCloudWithBackup), free >= 100);
                assert!(s.can_apply(KeepLocalUpload));
                assert_eq!(s.can_apply(PlayWithoutSyncing), held);
                if free >= 100 {
                    assert_eq!(s.click_control(Action(UseCloudWithBackup), 15), None);
                    assert!(s.control_enabled(Continue));
                    assert_eq!(s.click_control(Continue, 16), Some(UseCloudWithBackup));
                }
                assert_eq!(reads, [CheckAgain]);
            }
        }
    }

    #[test]
    fn w52_m28e_late_cross_volume_space_reply_updates_once_without_oscillation_and_resets_to_cancel() {
        use ConflictAction::*;
        use ReviewControl::*;
        use client::{Event, LaunchOutcome, LaunchPhase, LaunchScope};
        use model::RestoreSpace::{Measured, Unknown};

        // Held launch: Library retains the initial hold report (Unknown space), while State receives
        // a late cross-volume shortage on the exact same live review token. live_held_report keeps
        // sync_launch_hold and revalidate aligned so the modal resets once and arms cleanly next frame.
        let scope = LaunchScope { owner: 7, login_epoch: 9, app_id: 440, turn: 15, phase: LaunchPhase::Cloud };
        let mut initial = sample_report(true);
        initial.bind_restore_space(Unknown);
        let mut late_shortage = initial.clone();
        late_shortage.bind_restore_space(Measured { required: 700, available: 512 });

        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
        state.apply(&Event::CloudReviewOrigin {
            owner: 7, epoch: 9, app_id: 440, report: initial.review.clone().unwrap(), origin: Some(scope),
        });
        state.apply(&Event::CloudReport { report: initial.clone(), held_launch: Some(client::LaunchArgs::user(String::new())) });
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::HeldCloudReview });

        let mut modal = ReviewModal::default();
        let args = client::LaunchArgs::user(String::new());
        let dir = PathBuf::from("/run/media/sd0/SteamLibrary/steamapps/common/Game");
        let resolved = live_held_report(&state, scope, initial.clone());
        modal.sync_launch_hold(7, Some((440, dir.clone(), resolved, args.clone(), DriveLocation::SdCard)), 10);
        {
            let s = modal.session.as_mut().unwrap();
            s.origin = Some(scope);
            s.login_epoch = 9;
            assert_eq!(s.click_control(Action(UseCloudWithBackup), 11), None);
            assert_eq!(s.selected_source(), Some(UseCloudWithBackup));
        }

        // Late cross-volume space shortage lands in State while Library's cached hold still has `initial`.
        state.cloud.insert(440, late_shortage.clone());
        let resolved_12 = live_held_report(&state, scope, initial.clone());
        assert_eq!(resolved_12.restore_space(), Some(Measured { required: 700, available: 512 }));
        modal.sync_launch_hold(7, Some((440, dir.clone(), resolved_12, args.clone(), DriveLocation::SdCard)), 12);
        modal.revalidate(12, 7, true, |_| false, None, None, |_| state.cloud.get(&440));
        {
            let s = modal.session.as_ref().unwrap();
            assert_eq!(s.report.restore_space(), Some(Measured { required: 700, available: 512 }));
            assert_eq!(s.focused_control(), Action(Cancel));
            assert_eq!(s.selected_source(), None);
            assert!(!s.armed(12));
            assert!(!s.can_apply(UseCloudWithBackup));
            assert!(s.can_apply(CheckAgain));
        }

        // Subsequent frame: sync_launch_hold + revalidate must NOT ping-pong or re-disarm the modal.
        let resolved_13 = live_held_report(&state, scope, initial);
        modal.sync_launch_hold(7, Some((440, dir.clone(), resolved_13, args, DriveLocation::SdCard)), 13);
        modal.revalidate(13, 7, true, |_| false, None, None, |_| state.cloud.get(&440));
        {
            let s = modal.session.as_mut().unwrap();
            assert!(s.armed(13), "late capacity update must settle once without per-frame reset");
            assert_eq!(s.focused_control(), Action(Cancel));
            assert_eq!(s.handle_press(Press::B, 13), Some(Cancel));
        }

        // Manual review: open_manual also refreshes capacity on the same receipt and resets to Cancel.
        let mut manual = ReviewModal::default();
        let mut open_report = sample_report(true);
        open_report.restore_receipt = None;
        manual.open_manual(7, 440, dir.clone(), open_report.clone(), DriveLocation::SdCard, 20);
        assert_eq!(manual.session.as_mut().unwrap().click_control(Action(UseCloudWithBackup), 21), None);
        assert_eq!(manual.session.as_ref().unwrap().selected_source(), Some(UseCloudWithBackup));
        let mut manual_late = open_report.clone();
        manual_late.bind_restore_space(Measured { required: 800, available: 300 });
        manual.open_manual(7, 440, dir, manual_late.clone(), DriveLocation::SdCard, 22);
        let ms = manual.session.as_mut().unwrap();
        assert_eq!(ms.report.restore_space(), Some(Measured { required: 800, available: 300 }));
        assert_eq!(ms.focused_control(), Action(Cancel));
        assert_eq!(ms.selected_source(), None);
        assert!(!ms.can_apply(UseCloudWithBackup));
        assert!(ms.can_apply(CheckAgain));

        // Clean CheckAgain resolving state settles when capacity refreshes on the same receipt.
        ms.begin_resolving(CheckAgain);
        let mut recovered = manual_late;
        recovered.bind_restore_space(Measured { required: 800, available: 2_048 });
        manual.revalidate(23, 7, true, |_| false, None, None, |_| Some(&recovered));
        let ms = manual.session.as_ref().unwrap();
        assert!(ms.resolving.is_none());
        assert_eq!(ms.report.restore_space(), Some(Measured { required: 800, available: 2_048 }));
        assert_eq!(ms.focused_control(), Action(Cancel));
        assert!(ms.can_apply(UseCloudWithBackup));
    }


    #[test]
    fn m54s_same_second_size_shortage_and_offline_require_new_choice() {
        use ConflictAction::*;
        use ReviewControl::{Action, Continue};
        use model::RestoreSpace::Measured;
        for (choice, size, text_scale) in [
            (UseCloudWithBackup, 1.0, 1.0),
            (KeepLocalUpload, 1.5, 1.5),
        ] {
            let mut report = sample_report(true);
            let long = format!("fixture/{}slot.sav", "SyntheticDirectoryWithLongPath/".repeat(7));
            report.conflicts[0].name = long.clone();
            report.files[0].name = long.clone();
            report.files[0].raw = long.clone();
            report.conflicts[0].local_time = report.conflicts[0].cloud_time;
            report.conflicts[0].local_size = 2049;
            report.bind_restore_space(Measured { required: 8192, available: 16384 });
            assert_ne!(report.conflicts[0].local_size, report.conflicts[0].cloud_size);
            assert!(report_ready(&report));
            let mut session = ReviewSession::open(7, 440, PathBuf::from("fixture/install"),
                report.clone(), None, DriveLocation::Internal, 10);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0., 0.), vec2(900., 600.));
            let source = Action(choice);
            let source_rect = Rect::from_min_size(pos2(20., 300.), vec2(300., 56.));
            let next_rect = Rect::from_min_size(pos2(20., 380.), vec2(300., 56.));
            let cancel_rect = Rect::from_min_size(pos2(340., 380.), vec2(300., 56.));
            let draw = |session: &mut ReviewSession, frame: u64, scale: f32,
                        events: Vec<egui::Event>, presses: &[(Press,bool)],
                        textures: &mut crate::test_textures::FrameTextures| {
                let mut result = None;
                let mut shown = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    focused: true, time: Some(frame as f64 / 10.), events: events.clone(),
                    ..Default::default() }, |ui| {
                    session.observe_layout_scope(screen, size, scale, 1., frame);
                    let pointer_allowed = session.observe_pointer_projection(&events);
                    let id = session.presentation_identity(1, 7, 0, screen, size, true);
                    let galley = review_wrapped(ui.painter(), &session.report.conflicts[0].name,
                        egui::FontId::proportional(18. * scale), Color32::WHITE, 250.);
                    assert_eq!(galley.job.text, long);
                    assert!(!galley.elided && galley.rows.len() > 1);
                    ui.painter().galley(pos2(20., 10.), galley, Color32::WHITE);
                    let mut targets = vec![(Action(Cancel), cancel_rect)];
                    for (control, rect) in [(source, source_rect), (Continue, next_rect)] {
                        if session.control_enabled(control) { targets.push((control, rect)); }
                    }
                    shown = targets.iter().any(|(c,_)| *c == Continue);
                    let ready = session.armed(frame) && !session.reconcile_painted_focus(&targets);
                    let mut clicked = None;
                    for (control, rect) in &targets {
                        if ready && pointer_allowed && ui.interact(*rect,
                            session.pointer_control_id(id,*control,*rect), Sense::click()).clicked() {
                            clicked = Some(*control);
                        }
                    }
                    let hardware = session.route_review_press_in_presentation(presses, frame,
                        session.armed(frame), ready, ReviewPresentation::Painted(&targets), || {});
                    result = apply_review_pointer(session, hardware, !presses.is_empty(), clicked, frame);
                });
                textures.finish(&mut out);
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(t) if t.galley.job.text == long && !t.galley.elided)));
                (result,shown)
            };
            let press = |p| [(p,false)];
            let at = next_rect.center();
            let edge = |pressed| egui::Event::PointerButton { pos: at,
                button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            let touch = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1),
                id: egui::TouchId(2), phase, pos: at, force: None };
            assert_eq!(draw(&mut session, 11, text_scale, vec![], &press(Press::Move(Dir::Up)), &mut textures).0,None);
            assert_eq!(session.focused_control(), source);
            assert_eq!(draw(&mut session, 12, text_scale, vec![], &press(Press::A), &mut textures).0,None);
            assert_eq!(session.selected_source(),Some(choice));
            assert_eq!(draw(&mut session, 13,text_scale,vec![],&press(Press::Move(Dir::Down)),&mut textures).0,None);
            assert_eq!(session.focused_control(),Continue);
            assert_eq!(draw(&mut session,14,text_scale,vec![touch(egui::TouchPhase::Start),egui::Event::PointerMoved(at),edge(true)],&[],&mut textures).0,None);

            // Same opaque token, path and timestamps, differing only in bytes.
            let mut next = report.clone();
            next.conflicts[0].local_size += 1;
            assert!(report_ready(&next));
            assert!(!session.admits_dispatch(choice,7,true,Some(&next)), "same-second size drift must fence both choices");
            session.replace_presented_report(next.clone(),15);
            assert_eq!(draw(&mut session,15,text_scale,vec![],&press(Press::A),&mut textures),(None,false));
            assert_eq!(draw(&mut session,16,text_scale,vec![touch(egui::TouchPhase::End),edge(false),egui::Event::PointerGone],&[],&mut textures),(None,false));
            assert_eq!(session.focused_control(),Action(Cancel));
            draw(&mut session,17,text_scale,vec![],&press(Press::Move(Dir::Up)),&mut textures);
            draw(&mut session,18,text_scale,vec![],&press(Press::A),&mut textures);
            assert_eq!(session.selected_source(),Some(choice));

            // Capacity is bound to the unchanged report, not a new version.
            let mut short = next.clone();
            short.bind_restore_space(Measured { required: 8192, available: 8191 });
            assert!(!session.admits_dispatch(choice,7,true,Some(&short)), "warning boundary invalidates even local consent");
            session.refresh_presented_capacity(&short,19);
            assert_eq!(draw(&mut session,19,text_scale+0.25,vec![],&press(Press::A),&mut textures),(None,false));
            assert_eq!(session.focused_control(),Action(Cancel));
            assert!(session.can_apply(KeepLocalUpload));
            assert!(!session.can_apply(UseCloudWithBackup));
            assert!(!session.admits_dispatch(KeepLocalUpload,7,false,Some(&short)), "network failure must reject the staged action");
            let mut failed = short.clone();
            failed.errors.push((long.clone(),"synthetic interrupted read".to_owned()));
            assert!(!session.admits_dispatch(KeepLocalUpload,7,true,Some(&failed)));
            session.refresh_presented_capacity(&next,20);
            draw(&mut session,21,text_scale+0.25,vec![],&press(Press::Move(Dir::Up)),&mut textures);
            draw(&mut session,22,text_scale+0.25,vec![],&press(Press::A),&mut textures);
            assert_eq!(session.selected_source(),Some(choice));
            draw(&mut session,23,text_scale+0.25,vec![],&press(Press::Move(Dir::Down)),&mut textures);
            assert_eq!(session.focused_control(),Continue);
            assert!(!session.admits_dispatch(choice,7,false,Some(&next)));
            assert_eq!(draw(&mut session,24,text_scale+0.25,vec![],&[(Press::A,false),(Press::B,false)],&mut textures).0,Some(Cancel));
            assert_eq!(session.selected_source(),None);
            assert_eq!(session.focused_control(),Action(Cancel));
            draw(&mut session,25,text_scale+0.25,vec![],&press(Press::Move(Dir::Up)),&mut textures);
            draw(&mut session,26,text_scale+0.25,vec![],&press(Press::A),&mut textures);
            draw(&mut session,27,text_scale+0.25,vec![],&press(Press::Move(Dir::Down)),&mut textures);
            assert_eq!(draw(&mut session,28,text_scale+0.25,vec![],&press(Press::A),&mut textures).0,Some(choice));
            assert!(session.admits_dispatch(choice,7,true,Some(&next)));
            assert_eq!(draw(&mut session,29,text_scale+0.25,vec![],&press(Press::A),&mut textures).0,None);
        }
    }

    #[test]
    fn m56i_reordered_equal_metadata_later_cloud_and_recovery_keep_presentation_scope() {
        use ConflictAction::*;
        use ReviewControl::{Action, Continue};
        use model::RestoreSpace::Measured;
        for text_s in [1.0, 1.5] {
            let mut report = sample_report(true);
            let first = "synthetic/VeryLongLocalizedComparisonEntry/".repeat(5) + "slot.dat";
            report.conflicts[0].name = first.clone();
            report.files[0].name = first.clone();
            report.files[0].raw = first.clone();
            report.conflicts[0].local_time = report.conflicts[0].cloud_time;
            report.conflicts[0].local_size = report.conflicts[0].cloud_size;
            report.bind_restore_space(Measured { required: 8192, available: 16384 });
            assert!(equal_metadata_conflict_note(&report.conflicts[0], Some(&report.files[0])).is_some());
            assert!(report_ready(&report));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0., 0.), vec2(800., 640.));
            let mut session = ReviewSession::open(7, 440, PathBuf::from("synthetic/install"),
                report.clone(), None, DriveLocation::Internal, 10);
            let source = Action(UseCloudWithBackup);
            let cancel = Action(Cancel);
            let labels = [(Continue, "Continue with the reviewed copy only after the independent decision"),
                (cancel, "Cancel"), (Action(CheckAgain), "Refresh comparison measurements")];
            let mut witnessed = false;
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen), ..Default::default()}, |ui| {
                let width = 320.0;
                let (buttons, height) = measure_review_footer(ui, &labels, width, 1., text_s, true);
                let offset = vec2(20., 400.);
                let footer_clip = Rect::from_min_size(pos2(offset.x, offset.y), vec2(width, height));
                assert!(buttons.iter().all(|b| b.label_complete && review_fully_visible(b.local.translate(offset), footer_clip)));
                for (i,b) in buttons.iter().enumerate() {
                    let rect=b.local.translate(offset);
                    for earlier in &buttons[..i] {
                        assert!(!rect.intersect(earlier.local.translate(offset)).is_positive());
                    }
                    let galley=b.steam_label.clone().unwrap();
                    let ink=review_footer_ink(&galley);
                    let at=rect.center()-ink.center().to_vec2();
                    assert!(review_fully_visible(ink.translate(at.to_vec2()), rect));
                    ui.painter().with_clip_rect(rect).galley(at,galley,Color32::WHITE);
                }
                let cloud_rect = Rect::from_min_size(pos2(20.,200.),vec2(145.,100.));
                let local_rect = Rect::from_min_size(pos2(175.,200.),vec2(145.,100.));
                let sources=[(UseCloudWithBackup,cloud_rect),(KeepLocalUpload,local_rect)];
                let src_clip=cloud_rect.union(local_rect);
                let targets=painted_review_targets(&session,sources,src_clip,&buttons,offset,footer_clip,true);
                assert!(!targets.iter().any(|(c,_)| *c==Continue));
                assert_eq!(session.click_control(source, 11),None);
                assert_eq!(session.selected_source(),Some(UseCloudWithBackup));
                let targets=painted_review_targets(&session,sources,src_clip,&buttons,offset,footer_clip,true);
                let cont=targets.iter().find(|(c,_)| *c==Continue).unwrap().1;
                session.set_focus(Continue);
                // A complete geometry rectangle is not evidence of a complete label.
                let mut unreadable=measure_review_footer(ui,&labels,width,1.,text_s,true).0;
                unreadable[0].label_complete=false;
                let no_continue=painted_review_targets(&session,sources,src_clip,&unreadable,offset,footer_clip,true);
                assert!(!no_continue.iter().any(|(c,_)|*c==Continue));
                assert!(session.reconcile_painted_focus(&no_continue));
                assert_eq!(session.focused_control(),cancel);
                let old_contact=session.pointer_control_id(Id::new("fixture-review"),Continue,cont);
                let mut later=report.clone();
                later.conflicts[0].cloud_time+=1;
                later.files[0].time+=1;
                later.conflicts.reverse();
                later.files.reverse();
                let later_row=later.conflicts.iter().find(|c|c.name==first).unwrap();
                let later_file=later.files.iter().find(|f|f.name==first).unwrap();
                assert_eq!(reviewed_cloud_time(later_row,later_file),later_row.local_time+1);
                assert!(equal_metadata_conflict_note(later_row,Some(later_file)).is_none());
                assert!(!session.admits_dispatch(UseCloudWithBackup,7,true,Some(&later)));
                session.reading.first_visible=Some(first.clone());
                session.replace_presented_report(later.clone(),12);
                assert_eq!(session.reading.reveal.as_deref(),Some(first.as_str()));
                assert!(session.selected_source().is_none());
                assert_eq!(session.focused_control(),cancel);
                assert_ne!(old_contact,session.pointer_control_id(Id::new("fixture-review"),Continue,cont));
                assert_eq!(session.click_control(source,12),None);
                assert!(session.selected_source().is_none());
                assert_eq!(session.click_control(source,13),None);
                assert_eq!(session.selected_source(),Some(UseCloudWithBackup));
                let mut short=later.clone();
                short.bind_restore_space(Measured{required:8192,available:8191});
                session.refresh_presented_capacity(&short,14);
                assert!(session.selected_source().is_none());
                assert!(!session.can_apply(UseCloudWithBackup));
                assert!(session.can_apply(CheckAgain));
                let (recover,recover_h,restricted)=fit_review_footer(ui,&labels,width,1.,text_s,true,80.,80.);
                assert!(restricted && recover_h<=80.);
                assert!(recover.iter().all(|b| b.control.safe_without_comparison()));
                let recover_clip=Rect::from_min_size(pos2(offset.x,offset.y),vec2(width,recover_h));
                let recovery_targets=painted_review_targets(&session,sources,src_clip,&recover,offset,recover_clip,false);
                assert!(recovery_targets.iter().all(|(c,_)| c.safe_without_comparison()));
                assert_eq!(session.route_review_press(&[(Press::A,false),(Press::B,false)],15,true,
                    ReviewPresentation::Painted(&recovery_targets),||{}),Some(Cancel));
                assert!(session.selected_source().is_none());
                let mut reopened=ReviewSession::open(7,440,PathBuf::from("synthetic/install"),
                    later,None,DriveLocation::Internal,16);
                assert_eq!(reopened.focused_control(),cancel);
                assert_ne!(session.reading_id(),reopened.reading_id());
                assert_eq!(reopened.click_control(source,16),None);
                assert!(reopened.selected_source().is_none());
                // Fresh staging is still available without issuing any backend action.
                assert_eq!(reopened.click_control(Action(KeepLocalUpload),17),None);
                assert_eq!(reopened.selected_source(),Some(KeepLocalUpload));
                assert_eq!(reopened.handle_press(Press::B,18),Some(Cancel));
                assert!(reopened.selected_source().is_none());
                witnessed=true;
            });
            textures.finish(&mut out);
            assert!(witnessed);
        }
    }
}
