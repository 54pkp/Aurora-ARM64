//! File actions belong to one Properties window. An app-wide sync report may
//! describe the list *before* an upload. Only trust a requested Check cycle.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Browser {
    scope: Option<(u64, u32, PathBuf)>,
    phase: Phase,
    pub open: bool,
    pub submitted: bool,
    pub selection: Option<Selection>,
    frame: Option<u64>,
    focused: bool,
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
        if owner == 0 || app == 0 || dir.as_os_str().is_empty() {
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
        self.phase = if self.scope.is_some() {
            Phase::Sent(now + Duration::from_secs(12))
        } else {
            Phase::Idle
        };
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
    fn missing_install_clears_a_previous_destructive_selection() {
        let mut b = selected();
        b.bind(1, 10, Path::new(""), 5, true);
        assert!(b.scope.is_none() && b.selection.is_none() && !b.open);
        assert!(b.confirm(&sample(), 6).is_none());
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
}
