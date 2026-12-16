//! File actions belong to one Properties window. An app-wide sync report may
//! describe the list *before* an upload. Only trust a requested Check cycle.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Reason Aurora must stay quiet and skip automatic cloud sync / conflict prompts.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncSkipReason {
    GlobalDisabled,
    AppDisabled,
    UnsupportedByApp,
    OfficialSteamHandoff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SyncPolicy {
    global_enabled: bool,
    app_disabled: bool,
    app_supports_cloud: bool,
    official_handoff: bool,
}

impl Default for SyncPolicy {
    fn default() -> Self {
        Self {
            global_enabled: true,
            app_disabled: false,
            app_supports_cloud: true,
            official_handoff: false,
        }
    }
}

/// Explicit user choice in the Properties cloud conflict review UI.
/// Always defaults to `Cancel` (safe, non-destructive).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ConflictChoice {
    #[default]
    Cancel,
    KeepLocalUpload,
    UseCloudWithBackup,
}

/// Per-file local vs cloud conflict metadata and explicit consequences.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConflictFileSummary {
    pub name: String,
    pub local_time: u64,
    pub local_size: u64,
    pub cloud_time: u64,
    pub cloud_size: u64,
    pub has_cloud_copy: bool,
    pub keep_local_consequence: String,
    pub keep_cloud_consequence: String,
}

/// Verified dual-side conflict review state bound to one `CloudReport::review` receipt.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct ConflictState {
    pub app_id: u32,
    pub local_count: usize,
    pub local_total_bytes: u64,
    pub local_latest_time: u64,
    pub cloud_count: usize,
    pub cloud_total_bytes: u64,
    pub cloud_latest_time: u64,
    pub can_use_cloud: bool,
    pub files: Vec<ConflictFileSummary>,
    pub selected: ConflictChoice,
    pub keep_local_consequence: String,
    pub keep_cloud_consequence: String,
    pub cancel_consequence: String,
    pub backup_dir: Option<PathBuf>,
    opened_frame: u64,
    receipt: Arc<()>,
    submitted_choice: Option<ConflictChoice>,
}

/// Explicit, idempotent conflict resolution emitted after user confirmation.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConflictResolution {
    Cancelled,
    KeepLocal { names: Vec<String> },
    UseCloudWithBackup { names: Vec<String> },
}

#[derive(Default)]
pub(crate) struct Browser {
    scope: Option<(u64, u32, PathBuf)>,
    phase: Phase,
    pub open: bool,
    pub submitted: bool,
    pub selection: Option<Selection>,
    frame: Option<u64>,
    focused: bool,
    policy: SyncPolicy,
    #[cfg_attr(not(test), allow(dead_code))]
    notified_skip: Option<SyncSkipReason>,
    #[cfg_attr(not(test), allow(dead_code))]
    conflict: Option<ConflictState>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Sent(Instant),
    Checking,
    Listed(ListingSnapshot),
    Failed,
}

#[derive(Clone, PartialEq, Eq)]
struct ListedFile {
    raw: String,
    name: String,
    size: u64,
    time: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct ListingSnapshot {
    app_id: u32,
    finished: u64,
    cloud_files: usize,
    conflicts_len: usize,
    files: Vec<ListedFile>,
}

impl ListingSnapshot {
    fn from_report(report: &model::CloudReport) -> Self {
        Self {
            app_id: report.app_id,
            finished: report.finished,
            cloud_files: report.cloud_files as usize,
            conflicts_len: report.conflicts.len(),
            files: report
                .files
                .iter()
                .map(|f| ListedFile {
                    raw: f.raw.clone(),
                    name: f.name.clone(),
                    size: f.size,
                    time: f.time,
                })
                .collect(),
        }
    }

    fn matches(&self, report: &model::CloudReport) -> bool {
        self.app_id == report.app_id
            && self.finished == report.finished
            && self.cloud_files == report.cloud_files as usize
            && self.conflicts_len == report.conflicts.len()
            && report.errors.is_empty()
            && report.uploaded == 0
            && report.downloaded == 0
            && !report.review_changed
            && self.files.len() == report.files.len()
            && self
                .files
                .iter()
                .zip(&report.files)
                .all(|(a, b)| a.raw == b.raw && a.name == b.name && a.size == b.size && a.time == b.time)
    }
}

pub(crate) struct Selection {
    pub names: Vec<String>,
    pub label: String,
    pub frame: u64,
}

impl Browser {
    pub fn bind(&mut self, owner: u64, app: u32, dir: &Path, frame: u64, focused: bool) {
        if owner == 0 || app == 0 {
            *self = Self::default();
            return;
        }
        if !self.scope.as_ref().is_some_and(|(o, a, d)| (*o, *a, d.as_os_str()) == (owner, app, dir.as_os_str())) {
            *self = Self { scope: Some((owner, app, dir.into())), ..Default::default() };
        }
        if !focused || !self.open || self.frame.is_none_or(|last| frame < last || frame - last > 1) {
            self.selection = None;
        }
        self.focused = focused;
        self.frame = Some(frame);
    }

    pub fn request(&mut self, now: Instant) {
        self.selection = None;
        self.open = false;
        self.submitted = false;
        self.phase = if self.scope.is_some() && self.allows_sync() {
            Phase::Sent(now + Duration::from_secs(12))
        } else {
            Phase::Idle
        };
    }

    /// Update global/per-game cloud sync settings, app `ufs` support, and
    /// official Steam handoff ownership for this Properties window.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_sync_policy(
        &mut self,
        global_enabled: bool,
        app_disabled: bool,
        app_supports_cloud: bool,
        official_handoff: bool,
    ) {
        let next = SyncPolicy {
            global_enabled,
            app_disabled,
            app_supports_cloud,
            official_handoff,
        };
        if self.policy != next {
            self.policy = next;
            if self.skip_reason().is_none() {
                self.notified_skip = None;
            }
        }
        if !self.allows_sync() {
            self.conflict = None;
            self.selection = None;
            self.submitted = false;
            if matches!(self.phase, Phase::Sent(_) | Phase::Checking) {
                self.phase = Phase::Idle;
            }
        }
    }

    /// Why Aurora must skip syncing and suppress conflict prompts, if any.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn skip_reason(&self) -> Option<SyncSkipReason> {
        if self.policy.official_handoff {
            Some(SyncSkipReason::OfficialSteamHandoff)
        } else if !self.policy.app_supports_cloud {
            Some(SyncSkipReason::UnsupportedByApp)
        } else if !self.policy.global_enabled {
            Some(SyncSkipReason::GlobalDisabled)
        } else if self.policy.app_disabled {
            Some(SyncSkipReason::AppDisabled)
        } else {
            None
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn allows_sync(&self) -> bool {
        self.skip_reason().is_none()
    }

    /// Emit at most one status notice for an active official Steam handoff, and
    /// emit ZERO notifications when cloud sync is globally/per-game disabled or
    /// unsupported by the app.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn take_skip_notice(&mut self) -> Option<SyncSkipReason> {
        let reason = self.skip_reason()?;
        match reason {
            SyncSkipReason::GlobalDisabled
            | SyncSkipReason::AppDisabled
            | SyncSkipReason::UnsupportedByApp => None,
            SyncSkipReason::OfficialSteamHandoff => {
                if self.notified_skip == Some(reason) {
                    None
                } else {
                    self.notified_skip = Some(reason);
                    Some(reason)
                }
            }
        }
    }

    // The command can be rejected before CloudSyncing, without a report.
    // Expire only the UI wait. Never resend, or clear an active engine job.
    pub fn waiting(&mut self, now: Instant) -> Option<Duration> {
        if let Phase::Sent(deadline) = self.phase {
            if deadline > now { return Some(deadline - now); }
            self.phase = Phase::Failed;
        }
        None
    }

    pub fn started(&mut self, app: u32, now: Instant) {
        if !self.scope.as_ref().is_some_and(|s| s.1 == app) { return; }
        self.selection = None;
        self.phase = if matches!(self.phase, Phase::Sent(deadline) if now < deadline) {
            Phase::Checking
        } else { Phase::Idle };
    }

    pub fn finished(&mut self, report: &model::CloudReport) {
        if !self.scope.as_ref().is_some_and(|s| s.1 == report.app_id) { return; }
        self.selection = None;
        if !self.allows_sync() {
            self.conflict = None;
            self.submitted = false;
            self.phase = Phase::Idle;
            return;
        }
        // Delete is followed by a Check. Surface a failed, conflicting, or changed
        // result through the normal retry UI instead of masking it with the submission hint.
        if self.submitted
            && (!report.errors.is_empty() || !report.conflicts.is_empty() || report.review_changed)
        {
            self.submitted = false;
            self.phase = Phase::Failed;
            return;
        }
        let mut names = std::collections::HashSet::new();
        self.phase = if !matches!(self.phase, Phase::Checking) {
            Phase::Idle
        } else if report.finished == 0 || !report.errors.is_empty() || report.uploaded != 0
            || report.downloaded != 0 || report.review_changed
            || report.files.len() != report.cloud_files as usize
            || report.files.iter().any(|f| f.raw.is_empty() || !names.insert(&f.raw))
        {
            Phase::Failed
        } else {
            Phase::Listed(ListingSnapshot::from_report(report))
        };
    }

    pub fn failed(&self) -> bool { matches!(self.phase, Phase::Failed) }

    pub fn listed(&self, report: &model::CloudReport) -> bool {
        self.scope.as_ref().is_some_and(|s| s.1 == report.app_id)
            && matches!(&self.phase, Phase::Listed(snapshot) if snapshot.matches(report))
    }

    pub fn confirm(&mut self, report: &model::CloudReport, frame: u64) -> Option<Vec<String>> {
        let pick = self.selection.take()?;
        let contiguous = self.frame.is_some_and(|last| frame >= last && frame - last <= 1);
        if !self.open || !self.focused || !contiguous || !self.listed(report) || frame <= pick.frame
            || !report.conflicts.is_empty() || !report.errors.is_empty() || pick.names.is_empty()
        {
            return None;
        }
        let matches = if let [raw] = pick.names.as_slice() {
            report.files.iter().any(|file| file.raw == *raw)
        } else {
            report.files.iter().map(|f| &f.raw).eq(&pick.names)
        };
        if !matches { return None; }
        self.phase = Phase::Idle;
        self.submitted = true;
        Some(pick.names)
    }

    /// Surface dual-side conflict metadata (local & cloud timestamps, sizes, and
    /// consequences) bound to `report.review`, defaulting selection to `Cancel`.
    /// Returns `None` (zero false conflict prompts) when sync is disabled,
    /// unsupported, owned by official Steam handoff, or when the report has no
    /// valid conflict receipt.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open_conflict(&mut self, report: &model::CloudReport, frame: u64) -> Option<&ConflictState> {
        if !self.allows_sync()
            || !self.scope.as_ref().is_some_and(|s| s.1 == report.app_id)
            || report.conflicts.is_empty()
            || !report.errors.is_empty()
        {
            self.conflict = None;
            return None;
        }
        let Some(receipt) = report.review.as_ref() else {
            self.conflict = None;
            return None;
        };
        if self
            .conflict
            .as_ref()
            .is_some_and(|c| c.app_id == report.app_id && Arc::ptr_eq(&c.receipt, receipt))
        {
            return self.conflict.as_ref();
        }

        let mut files = Vec::with_capacity(report.conflicts.len());
        let mut local_total_bytes = 0u64;
        let mut local_latest_time = 0u64;
        let mut cloud_count = 0usize;
        let mut cloud_total_bytes = 0u64;
        let mut cloud_latest_time = 0u64;

        for c in &report.conflicts {
            let has_cloud_copy = report.files.iter().any(|f| f.name == c.name);
            local_total_bytes = local_total_bytes.saturating_add(c.local_size);
            local_latest_time = local_latest_time.max(c.local_time);
            if has_cloud_copy {
                cloud_count += 1;
                cloud_total_bytes = cloud_total_bytes.saturating_add(c.cloud_size);
                cloud_latest_time = cloud_latest_time.max(c.cloud_time);
            }
            let keep_local_consequence = if has_cloud_copy {
                format!(
                    "Uploads local save ({} bytes, ts {}) and overwrites Steam Cloud copy ({} bytes, ts {}).",
                    c.local_size, c.local_time, c.cloud_size, c.cloud_time
                )
            } else {
                format!(
                    "Uploads local-only save ({} bytes, ts {}) to Steam Cloud.",
                    c.local_size, c.local_time
                )
            };
            let keep_cloud_consequence = if has_cloud_copy {
                format!(
                    "Creates a recoverable local backup of local save ({} bytes, ts {}) first, then overwrites local file with Steam Cloud copy ({} bytes, ts {}).",
                    c.local_size, c.local_time, c.cloud_size, c.cloud_time
                )
            } else {
                "No Steam Cloud copy exists for this file; local file will not be deleted.".to_owned()
            };
            files.push(ConflictFileSummary {
                name: c.name.clone(),
                local_time: c.local_time,
                local_size: c.local_size,
                cloud_time: c.cloud_time,
                cloud_size: c.cloud_size,
                has_cloud_copy,
                keep_local_consequence,
                keep_cloud_consequence,
            });
        }

        let local_count = files.len();
        let can_use_cloud = !files.is_empty() && files.iter().all(|f| f.has_cloud_copy);
        let keep_local_consequence = format!(
            "Keeps {local_count} local save file(s) ({local_total_bytes} bytes) and uploads them to Steam Cloud, replacing {cloud_count} cloud file(s)."
        );
        let keep_cloud_consequence = if can_use_cloud {
            format!(
                "Creates a recoverable local backup directory first, then overwrites {local_count} local save file(s) with {cloud_count} Steam Cloud file(s) ({cloud_total_bytes} bytes)."
            )
        } else {
            "Unavailable because one or more conflicting saves exist only locally; local-only files will not be deleted."
                .to_owned()
        };

        self.conflict = Some(ConflictState {
            app_id: report.app_id,
            local_count,
            local_total_bytes,
            local_latest_time,
            cloud_count,
            cloud_total_bytes,
            cloud_latest_time,
            can_use_cloud,
            files,
            selected: ConflictChoice::Cancel,
            keep_local_consequence,
            keep_cloud_consequence,
            cancel_consequence:
                "Cancels conflict resolution and leaves all local and Steam Cloud saves untouched."
                    .to_owned(),
            backup_dir: None,
            opened_frame: frame,
            receipt: Arc::clone(receipt),
            submitted_choice: None,
        });
        self.conflict.as_ref()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn conflict(&self) -> Option<&ConflictState> {
        self.conflict.as_ref()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn select_conflict_choice(&mut self, choice: ConflictChoice) -> bool {
        let Some(state) = self.conflict.as_mut() else {
            return false;
        };
        if choice == ConflictChoice::UseCloudWithBackup && !state.can_use_cloud {
            return false;
        }
        state.selected = choice;
        true
    }

    /// Record the recoverable local backup directory created before overwriting local files.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn record_backup_dir(&mut self, backup_dir: PathBuf) {
        if let Some(state) = self.conflict.as_mut() {
            state.backup_dir = Some(backup_dir);
        }
    }

    /// Confirm the currently selected conflict choice.
    /// - `Cancel` always cancels cleanly with zero mutations.
    /// - Destructive choices require focus, contiguous frame, a frame strictly
    ///   after `opened_frame`, and a matching live `report.review` receipt.
    /// - Idempotent: confirming the same conflict receipt a second time returns
    ///   `None` so retries/double-clicks never emit duplicate commits.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn confirm_conflict(
        &mut self,
        report: &model::CloudReport,
        frame: u64,
    ) -> Option<ConflictResolution> {
        if !self.allows_sync()
            || !self.scope.as_ref().is_some_and(|s| s.1 == report.app_id)
            || !self.focused
            || !self.frame.is_some_and(|last| frame >= last && frame - last <= 1)
            || !report.errors.is_empty()
            || report.conflicts.is_empty()
        {
            return None;
        }
        let receipt = report.review.as_ref()?;
        let matches_receipt = self
            .conflict
            .as_ref()
            .is_some_and(|c| c.app_id == report.app_id && Arc::ptr_eq(&c.receipt, receipt));
        if !matches_receipt {
            self.conflict = None;
            return None;
        }

        let choice = self.conflict.as_ref()?.selected;
        if choice == ConflictChoice::Cancel {
            self.conflict = None;
            return Some(ConflictResolution::Cancelled);
        }

        let state = self.conflict.as_mut()?;
        if frame <= state.opened_frame || state.submitted_choice.is_some() {
            return None;
        }
        if choice == ConflictChoice::UseCloudWithBackup && !state.can_use_cloud {
            return None;
        }
        let mut names = Vec::with_capacity(report.conflicts.len());
        for c in &report.conflicts {
            if !c.name.is_empty() && !names.contains(&c.name) {
                names.push(c.name.clone());
            }
        }
        if names.is_empty() {
            return None;
        }
        state.submitted_choice = Some(choice);
        Some(match choice {
            ConflictChoice::KeepLocalUpload => ConflictResolution::KeepLocal { names },
            ConflictChoice::UseCloudWithBackup => ConflictResolution::UseCloudWithBackup { names },
            ConflictChoice::Cancel => ConflictResolution::Cancelled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> model::CloudReport {
        model::CloudReport {
            app_id: 10, finished: 1337, cloud_files: 2,
            files: ["prefix//one", "prefix/two"].map(|name| model::CloudFile {
                raw: name.into(), name: name.replace("//", "/"), ..Default::default()
            }).into(),
            ..Default::default()
        }
    }

    fn selected() -> Browser {
        let mut b = Browser::default();
        let now = Instant::now();
        b.bind(1, 10, Path::new("/a"), 4, true);
        b.request(now);
        b.started(10, now);
        b.finished(&sample());
        b.open = true;
        b.selection = Some(Selection { names: vec!["prefix//one".into()], label: "one".into(), frame: 4 });
        b
    }

    #[test]
    fn failed_delete_check_retires_submission_and_requires_fresh_list() {
        let mut b = selected();
        assert!(b.confirm(&sample(), 5).is_some());
        let mut failure = sample();
        failure.errors.push((String::new(), "interrupted".into()));
        failure.app_id = 11;
        b.finished(&failure);
        assert!(b.submitted);
        failure.app_id = 10;
        let now = Instant::now();
        b.started(10, now);
        b.finished(&failure);
        assert!(b.failed() && !b.submitted && !b.listed(&failure));
        assert!(b.confirm(&sample(), 6).is_none());
        b.request(now);
        b.started(10, now);
        b.finished(&sample());
        assert!(b.listed(&sample()) && b.selection.is_none());
    }

    #[test]
    fn exact_raw_name_once_after_a_separate_click() {
        assert!(selected().confirm(&sample(), 4).is_none());
        let mut b = selected();
        b.started(11, Instant::now());
        b.finished(&model::CloudReport { app_id: 11, ..Default::default() });
        assert_eq!(b.confirm(&sample(), 5).unwrap(), ["prefix//one"]);
        assert!(b.confirm(&sample(), 6).is_none());
        assert!(!b.listed(&sample()));
    }

    #[test]
    fn any_new_report_or_change_of_context_retires_the_dialog() {
        for (owner, app, dir, frame, focus) in [
            (2, 10, "/a", 5, true), (1, 20, "/a", 5, true), (1, 10, "/b", 5, true),
            (1, 10, "/a", 7, true), (1, 10, "/a", 5, false),
        ] {
            let mut b = selected();
            b.bind(owner, app, Path::new(dir), frame, focus);
            assert!(b.selection.is_none());
            assert!(b.confirm(&sample(), frame).is_none());
        }
        let mut b = selected();
        b.finished(&sample()); // Even an identical timestamp is another event.
        assert!(b.confirm(&sample(), 5).is_none());
        let mut b = selected();
        b.started(10, Instant::now());
        assert!(b.confirm(&sample(), 5).is_none());
    }

    #[test]
    fn check_requires_start_and_valid_list_and_can_retry_after_timeout() {
        let mut b = Browser::default();
        let now = Instant::now();
        b.bind(1, 10, Path::new("/a"), 4, true);
        b.request(now);
        assert!(b.waiting(now).is_some());
        assert!(b.waiting(now + Duration::from_secs(13)).is_none());
        assert!(b.failed());
        b.started(10, now + Duration::from_secs(14));
        b.finished(&sample());
        assert!(!b.listed(&sample()));
        b.request(now);
        b.finished(&sample());
        assert!(!b.listed(&sample()));
        for n in 0..4 {
            let mut r = sample();
            match n {
                0 => r.errors.push(("".into(), "failed".into())),
                1 => r.files[0].raw = r.files[1].raw.clone(),
                2 => r.downloaded = 1,
                _ => r.files.clear(),
            }
            b.request(now);
            b.started(10, now);
            b.finished(&r);
            assert!(b.failed() && !b.listed(&r));
        }
        b.request(now);
        b.started(10, now);
        b.finished(&sample());
        assert!(b.listed(&sample()));
    }

    #[test]
    fn delete_all_must_still_match_the_list() {
        let mut b = selected();
        let mut r = sample();
        b.selection.as_mut().unwrap().names = r.files.iter().map(|f| f.raw.clone()).collect();
        r.files[1].raw = "different".into();
        assert!(b.confirm(&r, 5).is_none());
        let mut r = sample();
        r.conflicts.push(Default::default());
        assert!(selected().confirm(&r, 5).is_none());
    }

    #[test]
    fn same_timestamp_different_listing_invalidates_confirmation_but_new_listing_works() {
        for change in 0..6 {
            let mut next = sample();
            match change {
                0 => next.files[0].size += 1,
                1 => next.files[1].time += 1,
                2 => next.files[0].raw = "prefix/one".into(),
                3 => next.files[1].name = "other".into(),
                4 => next.files.swap(0, 1),
                _ => next.review_changed = true,
            }
            let mut b = selected();
            assert!(!b.listed(&next));
            assert!(b.confirm(&next, 5).is_none());
            assert!(b.selection.is_none() && !b.submitted);
        }
    }

    #[test]
    fn closed_list_or_lost_focus_never_reuses_an_old_confirmation() {
        let mut b = selected();
        b.open = false;
        b.finished(&sample());
        assert!(b.selection.is_none() && !b.open && !b.listed(&sample()));
        let mut b = selected();
        let stale = b.selection.take();
        b.bind(1, 10, Path::new("/a"), 5, false);
        b.selection = stale;
        assert!(b.confirm(&sample(), 5).is_none());
        let mut b = selected();
        assert!(b.confirm(&sample(), 5).is_some());
        let mut conflict = sample();
        conflict.conflicts.push(Default::default());
        b.started(10, Instant::now());
        b.finished(&conflict);
        assert!(b.failed() && !b.submitted && !b.listed(&conflict));
    }

    #[test]
    fn closing_panel_logged_out_scope_frame_gap_and_review_change_retire_stale_state() {
        // Closing the file list retires any pending selection on the next bind even if reopened.
        let mut b = selected();
        b.open = false;
        b.bind(1, 10, Path::new("/a"), 5, true);
        assert!(b.selection.is_none());
        b.open = true;
        assert!(b.confirm(&sample(), 6).is_none());

        // Signed-out owner (0) or invalid app (0) resets all state and does not arm a Sent wait.
        for (owner, app) in [(0, 10), (1, 0)] {
            let mut b = selected();
            b.bind(owner, app, Path::new("/a"), 5, true);
            assert!(!b.open && !b.submitted && b.selection.is_none() && !b.listed(&sample()));
            b.request(Instant::now());
            assert!(b.waiting(Instant::now()).is_none() && !b.failed());
        }

        // Frame gap without bind cannot confirm a stale selection.
        let mut b = selected();
        assert!(b.confirm(&sample(), 8).is_none());

        // Post-delete Check reporting review_changed retires submitted into retryable Failed.
        let mut b = selected();
        assert!(b.confirm(&sample(), 5).is_some());
        let mut changed = sample();
        changed.review_changed = true;
        b.started(10, Instant::now());
        b.finished(&changed);
        assert!(b.failed() && !b.submitted && !b.listed(&changed));
    }

    fn conflict_report(with_cloud_copies: bool) -> model::CloudReport {
        let mut files = vec![model::CloudFile {
            raw: "saves/slot1.sav".into(),
            name: "saves/slot1.sav".into(),
            size: 64,
            time: 1_767_225_600,
        }];
        if with_cloud_copies {
            files.push(model::CloudFile {
                raw: "saves/slot2.sav".into(),
                name: "saves/slot2.sav".into(),
                size: 128,
                time: 1_767_225_800,
            });
        }
        model::CloudReport {
            app_id: 10,
            finished: 1_767_225_900,
            cloud_files: files.len() as u32,
            files,
            conflicts: vec![
                model::CloudConflict {
                    name: "saves/slot1.sav".into(),
                    local_time: 1_767_225_700,
                    cloud_time: 1_767_225_600,
                    local_size: 96,
                    cloud_size: 64,
                },
                model::CloudConflict {
                    name: "saves/slot2.sav".into(),
                    local_time: 1_767_225_850,
                    cloud_time: if with_cloud_copies { 1_767_225_800 } else { 0 },
                    local_size: 200,
                    cloud_size: if with_cloud_copies { 128 } else { 0 },
                },
            ],
            review: Some(Arc::new(())),
            ..Default::default()
        }
    }

    #[test]
    fn disabled_unsupported_and_official_handoff_suppress_conflicts_requests_and_duplicate_notices() {
        let report = conflict_report(true);
        let now = Instant::now();

        for (global, app_disabled, supported, handoff, expected_reason, expect_single_notice) in [
            (false, false, true, false, SyncSkipReason::GlobalDisabled, false),
            (true, true, true, false, SyncSkipReason::AppDisabled, false),
            (true, false, false, false, SyncSkipReason::UnsupportedByApp, false),
            (true, false, true, true, SyncSkipReason::OfficialSteamHandoff, true),
        ] {
            let mut b = Browser::default();
            b.bind(1, 10, Path::new("/a"), 4, true);
            b.set_sync_policy(global, app_disabled, supported, handoff);
            assert_eq!(b.skip_reason(), Some(expected_reason));
            assert!(!b.allows_sync());

            // No false conflict prompts and no check requests armed.
            assert!(b.open_conflict(&report, 4).is_none());
            assert!(b.conflict().is_none());
            b.request(now);
            assert!(b.waiting(now).is_none());
            b.finished(&report);
            assert!(!b.listed(&report) && !b.failed());

            // Disabled/unsupported emit zero notifications; official handoff emits at most one.
            if expect_single_notice {
                assert_eq!(b.take_skip_notice(), Some(SyncSkipReason::OfficialSteamHandoff));
                assert_eq!(b.take_skip_notice(), None);
            } else {
                assert_eq!(b.take_skip_notice(), None);
                assert_eq!(b.take_skip_notice(), None);
            }
        }
    }

    #[test]
    fn conflict_ui_surfaces_both_sides_defaults_to_cancel_records_backup_and_is_idempotent() {
        let report = conflict_report(true);
        let mut b = Browser::default();
        b.bind(1, 10, Path::new("/a"), 10, true);

        let state = b.open_conflict(&report, 10).expect("conflict state should open");
        assert_eq!(state.selected, ConflictChoice::Cancel);
        assert_eq!(state.local_count, 2);
        assert_eq!(state.local_total_bytes, 296);
        assert_eq!(state.local_latest_time, 1_767_225_850);
        assert_eq!(state.cloud_count, 2);
        assert_eq!(state.cloud_total_bytes, 192);
        assert_eq!(state.cloud_latest_time, 1_767_225_800);
        assert!(state.can_use_cloud);
        assert!(state.keep_local_consequence.contains("uploads them"));
        assert!(state.keep_cloud_consequence.contains("recoverable local backup"));
        assert!(state.cancel_consequence.contains("untouched"));

        // Default choice Cancel aborts cleanly with zero mutations.
        assert_eq!(b.confirm_conflict(&report, 10), Some(ConflictResolution::Cancelled));
        assert!(b.conflict().is_none());

        // Re-open, select UseCloudWithBackup: opening frame is blocked, next frame commits once.
        b.open_conflict(&report, 11).unwrap();
        assert!(b.select_conflict_choice(ConflictChoice::UseCloudWithBackup));
        assert!(b.confirm_conflict(&report, 11).is_none());
        b.bind(1, 10, Path::new("/a"), 12, true);
        let res = b.confirm_conflict(&report, 12).expect("explicit confirmation should apply");
        assert_eq!(
            res,
            ConflictResolution::UseCloudWithBackup {
                names: vec!["saves/slot1.sav".into(), "saves/slot2.sav".into()],
            }
        );
        b.record_backup_dir(PathBuf::from("/local-data/cloud-backups/10/rollback-20260101-000000"));
        assert_eq!(
            b.conflict().unwrap().backup_dir.as_deref(),
            Some(Path::new("/local-data/cloud-backups/10/rollback-20260101-000000"))
        );

        // Idempotency: repeated confirm on the same receipt emits zero duplicate commits.
        b.bind(1, 10, Path::new("/a"), 13, true);
        assert!(b.confirm_conflict(&report, 13).is_none());

        // Stale receipt is rejected.
        let mut stale = report.clone();
        stale.review = Some(Arc::new(()));
        assert!(b.confirm_conflict(&stale, 13).is_none());

        // Local-only conflict disables UseCloudWithBackup so local-only files are never deleted.
        let local_only = conflict_report(false);
        b.bind(1, 10, Path::new("/a"), 14, true);
        let lo_state = b.open_conflict(&local_only, 14).unwrap();
        assert!(!lo_state.can_use_cloud);
        assert!(!b.select_conflict_choice(ConflictChoice::UseCloudWithBackup));
        assert_eq!(b.conflict().unwrap().selected, ConflictChoice::Cancel);
    }
}
