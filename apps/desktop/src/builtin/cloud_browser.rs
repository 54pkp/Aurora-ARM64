//! File actions belong to one Properties window. An app-wide sync report may
//! describe the list *before* an upload. Only trust a requested Check cycle.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Compare the received payload against the report which State actually applied.
/// A matching AppID alone, or a legacy cached listing, is not a receipt.
pub(super) fn same_report(a: &model::CloudReport, b: &model::CloudReport) -> bool {
    a.app_id == b.app_id && a.finished == b.finished && a.errors == b.errors
        && a.review_changed == b.review_changed && a.uploaded == b.uploaded
        && a.downloaded == b.downloaded && a.up_to_date == b.up_to_date
        && a.cloud_files == b.cloud_files && a.cloud_bytes == b.cloud_bytes
        && a.quota_bytes == b.quota_bytes
        && a.cloud_list_size_incomplete == b.cloud_list_size_incomplete
        && a.cloud_usage_reported_by_quota == b.cloud_usage_reported_by_quota
        && a.conflicts.iter().map(|c| (&c.name,c.local_time,c.local_size,c.cloud_time,c.cloud_size))
            .eq(b.conflicts.iter().map(|c| (&c.name,c.local_time,c.local_size,c.cloud_time,c.cloud_size)))
        && a.files.iter().map(|f| (&f.raw,&f.name,f.size,f.time,f.size_reported))
            .eq(b.files.iter().map(|f| (&f.raw,&f.name,f.size,f.time,f.size_reported)))
        && match (&a.review,&b.review) {
            (None,None) => true, (Some(a),Some(b)) => std::sync::Arc::ptr_eq(a,b), _ => false
        }
}

/// Display metadata only. Listing/selection identity still uses the original
/// fields and current owner/readout stamp.
pub(super) fn file_size_label(file: &model::CloudFile) -> String {
    file.size_for_display().map_or_else(|| "\u{2014}".to_string(), ui::bytes)
}

/// Sort the view, not the admitted report. A zero or future timestamp
/// has no display date; exact path casing breaks ties without folding keys.
pub(super) fn date_order(files: &[model::CloudFile], now: u64) -> Vec<usize> {
    let date = |time| (time != 0 && time <= now).then_some(time);
    let mut order: Vec<_> = (0..files.len()).collect();
    order.sort_unstable_by(|&a, &b| {
        let a = &files[a];
        let b = &files[b];
        date(b.time)
            .cmp(&date(a.time))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.raw.cmp(&b.raw))
    });
    order
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RefreshScroll {
    Start,
    ReportRow(usize),
}

#[derive(Default)]
pub(crate) struct Browser {
    remote: Option<RemoteBrowse>,
    scope: Option<(u64, u32, PathBuf)>,
    phase: Phase,
    bound_epoch:Option<u64>,
    bound_account: Option<String>,
    last_turn:u64,
    checking_stamp:Option<client::state::CloudReadoutStamp>,
    listed_stamp:Option<client::state::CloudReadoutStamp>,
    pub open: bool,
    pub submitted: bool,
    pub selection: Option<Selection>,
    selection_origin: Option<(egui::Id, egui::Id, u64)>,
    return_focus: Option<(egui::Id, egui::Id, u64)>,
    visible_row: Option<RefreshAnchor>,
    refresh_view: Option<RefreshView>,
    restore_scroll: Option<RefreshScroll>,
    reviewed_row: Option<ListedFile>,
    readback: Option<(String, Readback)>,
    frame: Option<u64>,
    focused: bool,
}

/// Display-only metadata. Neither the payload nor its ticket is a comparison stamp.
struct RemoteBrowse {
    visit: client::cloud::BrowseVisit,
    until: Option<Instant>,
    rows: Option<std::sync::Arc<Vec<model::CloudFile>>>,
    expanded: bool,
    comparison: Option<(client::CloudReportSource, u64, Instant)>,
    compare_failed: bool,
    anchor: Option<RefreshAnchor>,
    reviewed: Option<ListedFile>,
    scroll_to: Option<usize>,
    readback: Option<(String, Readback)>,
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

impl ListedFile {
    fn from_file(file: &model::CloudFile) -> Self {
        Self { raw: file.raw.clone(), name: file.name.clone(), size: file.size, time: file.time }
    }

    fn matches(&self, file: &model::CloudFile) -> bool {
        self.raw == file.raw && self.name == file.name && self.size == file.size && self.time == file.time
    }

    fn exact_index(&self, report: &model::CloudReport) -> Option<usize> {
        report.files.iter().position(|file| self.matches(file))
    }
}

/// Scroll anchor only. It matches a unique original raw key across a paired
/// refresh without carrying metadata approval, focus, or command authority.
#[derive(Clone, PartialEq, Eq)]
struct RefreshAnchor {
    raw: String,
}

impl RefreshAnchor {
    fn from_file(file: &model::CloudFile) -> Option<Self> {
        (!file.raw.is_empty()).then(|| Self { raw: file.raw.clone() })
    }

    fn unique_index(&self, report: &model::CloudReport) -> Option<usize> {
        self.unique_file_index(&report.files)
    }

    fn unique_file_index(&self, files: &[model::CloudFile]) -> Option<usize> {
        if self.raw.is_empty() { return None; }
        let mut matches = files.iter().enumerate()
            .filter_map(|(idx, file)| (file.raw == self.raw).then_some(idx));
        let idx = matches.next()?;
        matches.next().is_none().then_some(idx)
    }
}

/// One closed Properties visit's display-only position. No receipt, command
/// ticket, report, selection, or confirmation survives a parent return.
pub(super) struct ReturnView {
    owner: u64,
    epoch: u64,
    account: String,
    app: u32,
    dir: PathBuf,
    anchor: RefreshAnchor,
}

impl ReturnView {
    pub(super) fn matches_app(&self, app: u32) -> bool { self.app == app }
}

/// Navigation only. It cannot carry a selection, focus or command across turns.
struct RefreshView {
    owner: u64,
    epoch: u64,
    after_turn: u64,
    anchor: Option<RefreshAnchor>,
    reviewed: Option<ListedFile>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Readback {
    Present,
    Missing,
    Unverified,
}

impl Readback {
    fn from_report(row: &ListedFile, report: &model::CloudReport) -> Self {
        if !report.conflicts.is_empty() || !report.errors.is_empty() {
            return Self::Unverified;
        }
        Self::from_files(row, &report.files)
    }

    fn from_files(row: &ListedFile, files: &[model::CloudFile]) -> Self {
        match files.iter().find(|file| file.raw == row.raw) {
            Some(file) if row.matches(file) && !row.raw.is_empty() && !row.name.is_empty()
                && files.iter().filter(|file| file.raw == row.raw).count() == 1
                && files.iter().filter(|file| file.name == row.name).count() == 1 => Self::Present,
            Some(_) => Self::Unverified, // same key, but a different or ambiguous version
            None if files.iter().any(|file| file.name == row.name) => Self::Unverified,
            None => Self::Missing,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ListingSnapshot {
    app_id: u32,
    finished: u64,
    cloud_files: usize,
    conflicts_len: usize,
    files: Vec<ListedFile>,
    ambiguous_display_names: std::collections::HashSet<String>,
}

impl ListingSnapshot {
    fn from_report(report: &model::CloudReport) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut ambiguous_display_names = std::collections::HashSet::new();
        for file in &report.files {
            if !seen.insert(file.name.as_str()) {
                ambiguous_display_names.insert(file.name.clone());
            }
        }
        Self {
            app_id: report.app_id,
            finished: report.finished,
            cloud_files: report.cloud_files as usize,
            conflicts_len: report.conflicts.len(),
            files: report
                .files
                .iter()
                .map(ListedFile::from_file)
                .collect(),
            ambiguous_display_names,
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
                .all(|(a, b)| a.matches(b))
    }
}

pub(crate) struct Selection {
    pub names: Vec<String>,
    pub label: String,
    pub frame: u64,
}

/// Different raw keys can normalize to the same displayed path. An
/// individual operation cannot rely on a label that names two files.
/// Do not normalize the command key or replace it with a different row.
pub(super) fn single_selectable(report: &model::CloudReport, raw: &str) -> bool {
    let mut matching = report.files.iter().filter(|file| file.raw == raw);
    let Some(file) = matching.next() else { return false; };
    !raw.is_empty() && !file.name.is_empty() && matching.next().is_none()
        && report.files.iter().filter(|other| other.name == file.name).count() == 1
}

pub(super) fn file_row_id(scope: egui::Id, file: &model::CloudFile) -> egui::Id {
    scope.with(("cloud-file", &file.raw, &file.name, file.size, file.time))
}

/// Give the actual auto-ID widgets an exact row root. A salted child scope
/// alone still uses its parent's auto counter as part of the unique widget ID.
pub(super) fn with_file_row<R>(
    ui: &mut egui::Ui,
    list: egui::Id,
    file: &model::CloudFile,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    ui.scope_builder(egui::UiBuilder::new().scope_id(file_row_id(list, file)), contents)
}

fn same_turn(a: client::state::CloudReadoutStamp, b: client::state::CloudReadoutStamp) -> bool {
    a.owner == b.owner && a.epoch == b.epoch && a.app_id == b.app_id && a.turn == b.turn
}

impl Browser {
    pub(super) fn needs_browse(&self) -> bool {
        self.remote.is_none() && matches!(self.phase, Phase::Idle) && !self.submitted
    }

    pub(super) fn return_view(&self, state: &client::State) -> Option<ReturnView> {
        let (owner, app, dir) = self.scope.as_ref()?;
        let epoch = self.bound_epoch?;
        if *owner != state.steam_id || epoch != state.launch_epoch
            || self.bound_account.as_deref() != Some(state.account.as_str())
            || !crate::offline_ui::cloud_live(state) { return None; }
        let anchor = if self.open && state.cloud.get(app).is_some_and(|r| self.listed_current(state, r)) {
            self.visible_row.clone()
        } else {
            let r = self.remote.as_ref()?;
            if !r.expanded { return None; }
            let anchor = r.anchor.as_ref()?;
            anchor.unique_file_index(r.rows.as_ref()?.as_slice())?;
            Some(anchor.clone())
        }?;
        Some(ReturnView { owner: *owner, epoch, account: state.account.clone(),
            app: *app, dir: dir.clone(), anchor })
    }

    // Consume once after binding the new visit, before a new Browse command.
    // The fresh receipt must uniquely contain the raw key before scrolling.
    pub(super) fn restore_return_view(&mut self, state: &client::State, view: Option<ReturnView>) {
        let Some(view) = view else { return };
        if self.focused && self.needs_browse()
            && self.scope.as_ref().is_some_and(|(o,a,d)| (*o,*a,d) == (view.owner,view.app,&view.dir))
            && self.bound_epoch == Some(view.epoch) && state.steam_id == view.owner
            && state.launch_epoch == view.epoch && state.account == view.account
            && self.bound_account.as_deref() == Some(state.account.as_str())
            && crate::offline_ui::cloud_live(state) {
            self.visible_row = Some(view.anchor);
            self.open = true;
        }
    }

    pub(super) fn browse(&mut self, now: Instant) -> Option<client::Command> {
        let (owner, app, _) = self.scope.as_ref()?;
        if !self.focused { return None; }
        let visit = client::cloud::BrowseVisit::new(*owner, self.bound_epoch?, *app)?;
        let command = client::Command::BrowsePropertiesFiles(visit.ticket());
        let mut previous = self.remote.take();
        let expanded = self.open || previous.as_ref().is_some_and(|r| r.expanded);
        let anchor = self.visible_row.take().or_else(|| previous.as_ref().and_then(|r| r.anchor.clone()));
        // A failed or superseded Browse has not read back this exact review.
        // Retain only the display witness; the new visit owns a new ticket.
        let reviewed = self.reviewed_row.take()
            .or_else(|| previous.as_mut().and_then(|r| r.reviewed.take()));

        self.clear_view();
        self.selection = None;
        self.selection_origin = None;
        self.return_focus = None;
        self.checking_stamp = None;
        self.listed_stamp = None;
        self.phase = Phase::Idle;
        self.open = false;
        self.submitted = false;
        self.remote = Some(RemoteBrowse { visit, until: Some(now + Duration::from_secs(12)),
            rows: None, expanded, comparison: None, compare_failed: false, anchor, reviewed, scroll_to: None, readback: None });
        Some(command)
    }

    pub(super) fn receive_remote(&mut self, state: &client::State, receipt: &client::cloud::BrowseReceipt, now: Instant) {
        let Some((_, app, _)) = self.scope.as_ref() else { return };
        let Some((ticket, files)) = self.remote.as_ref().and_then(|r|
            r.visit.read(receipt, state.steam_id, state.launch_epoch, *app)) else { return };
        self.remote_receipt(state, &ticket, &files, now);
    }

    #[cfg(test)]
    pub(super) fn receive_test_remote(&mut self, state: &client::State, ticket: &client::cloud::BrowseTicket,
        files: &[model::CloudFile], now: Instant) {
        self.remote_receipt(state, ticket, &Some(std::sync::Arc::new(files.to_vec())), now);
    }

    fn remote_receipt(&mut self, state: &client::State, ticket: &client::cloud::BrowseTicket,
        files: &Option<std::sync::Arc<Vec<model::CloudFile>>>, now: Instant) {
        if !self.focused || !crate::offline_ui::cloud_live(state)
            || self.bound_account.as_deref() != Some(state.account.as_str()) { return; }
        let Some((owner, app, _)) = self.scope.as_ref() else { return };
        let Some(r) = self.remote.as_mut() else { return };
        if *owner == state.steam_id && self.bound_epoch == Some(state.launch_epoch)
            && r.until.is_some_and(|deadline| now < deadline)
            && r.visit.accepts(ticket, *owner, state.launch_epoch, *app) {
            r.until = None;
            r.rows = files.clone();
            if let Some(files) = &r.rows {
                r.scroll_to = r.reviewed.as_ref().and_then(|row| files.iter().position(|file| row.matches(file)))
                    .or_else(|| r.anchor.as_ref().and_then(|anchor| anchor.unique_file_index(files)));
                r.readback = r.reviewed.take().map(|row| {
                    let result = Readback::from_files(&row, files);
                    (row.name, result)
                });
            }
        }
    }

    pub(super) fn remote_wait(&mut self, now: Instant) -> Option<Duration> {
        let r = self.remote.as_mut()?;
        let until = r.until?;
        if let Some(wait) = until.checked_duration_since(now).filter(|w| !w.is_zero()) { return Some(wait); }
        r.until = None;
        r.visit.retire();
        None
    }
    pub(super) fn remote_rows(&self) -> Option<(u64, bool, std::sync::Arc<Vec<model::CloudFile>>)> {
        let r = self.remote.as_ref()?;
        Some((r.visit.ticket().number(), r.expanded, r.rows.clone()?))
    }
    pub(super) fn remote_readback(&self) -> Option<(&str, Readback)> {
        self.remote.as_ref()?.readback.as_ref().map(|(name, result)| (name.as_str(), *result))
    }
    pub(super) fn take_remote_scroll(&mut self) -> Option<usize> {
        self.remote.as_mut()?.scroll_to.take()
    }
    pub(super) fn remember_remote_row(&mut self, file: &model::CloudFile) {
        if let Some(r) = self.remote.as_mut() { r.anchor = RefreshAnchor::from_file(file); }
    }
    pub(super) fn toggle_remote(&mut self) {
        if let Some(r) = &mut self.remote { r.expanded = !r.expanded; }
    }
    pub(super) fn remote_failed(&self) -> bool {
        self.remote.as_ref().is_some_and(|r| r.until.is_none() && r.rows.is_none())
    }

    /// New user intent; remote rows never supply a key for a write or a choice.
    pub(super) fn begin_management(&mut self, state: &client::State, dir: &Path, now: Instant) -> Option<client::Command> {
        let (owner, app, at) = self.scope.as_ref()?;
        let r = self.remote.as_mut()?;
        r.compare_failed = true;
        if !self.focused || *owner != state.steam_id || self.bound_epoch != Some(state.launch_epoch)
            || at != dir || !crate::offline_ui::cloud_live(state) || r.rows.is_none() { return None; }
        let source = client::CloudReportSource::capture(*owner, state.launch_epoch, *app, dir)?;
        let (command, request) = client::cloud::properties_compare_command(source.clone())?;
        r.comparison = Some((source, request, now + Duration::from_secs(12)));
        r.compare_failed = false;
        self.refresh_view = Some(RefreshView { owner: *owner, epoch: state.launch_epoch, after_turn: self.last_turn,
            anchor: r.anchor.clone(), reviewed: None });
        Some(command)
    }

    pub(super) fn management_waiting(&self) -> bool {
        self.remote.as_ref().is_some_and(|r| r.comparison.is_some() && !r.compare_failed)
            && self.listed_stamp.is_none()
    }
    pub(super) fn comparison_failed(&self) -> bool {
        self.remote.as_ref().is_some_and(|r| r.compare_failed)
    }

    /// Only an independently requested, current, applied local comparison can
    /// expose the existing management controls. Foreign generic begins/ends cannot.
    pub(super) fn management_current(&mut self, state: &client::State, now: Instant) -> bool {
        let Some(r) = self.remote.as_mut() else { return false };
        let Some((source, request, until)) = &r.comparison else { return false };
        if r.compare_failed || !self.focused { return false; }
        let read = state.cloud_read_for_request(source, *request);
        let report = read.and_then(|read| state.cloud_report_for(source, read));
        let stamp = state.cloud_readout_stamp(source.app_id());
        if let (Some(read), Some(report), Some(stamp)) = (read, report, stamp)
            && stamp.quota_read == read && stamp.issue.is_none() && !report.review_changed
            && report.errors.is_empty() && source.still_current()
            && state.cloud.get(&source.app_id()).is_some_and(|r| same_report(r, report)) {
            if self.listed_stamp != Some(stamp) {
                if now >= *until { r.compare_failed = true; return false; }
                self.last_turn = stamp.turn;
                self.phase = Phase::Checking;
                self.checking_stamp = Some(stamp);
                self.finish_with_stamp(stamp, report);
                self.open = self.listed_stamp.is_some();
            }
            return self.listed_current(state, report);
        }
        if self.listed_stamp.is_some() || read.is_some() || state.cloud_check_rejected(source, *request)
            || state.cloud_check_busy(source, *request) || now >= *until {
            r.compare_failed = true;
            self.selection = None;
            self.listed_stamp = None;
        }
        false
    }
    pub fn bind(&mut self, owner: u64, app: u32, dir: &Path, frame: u64, focused: bool) {
        if owner == 0 || app == 0 || dir.as_os_str().is_empty() {
            *self = Self::default();
            return;
        }
        if !self.scope.as_ref().is_some_and(|(o, a, d)| (*o, *a, d.as_os_str()) == (owner, app, dir.as_os_str())) {
            *self = Self { scope: Some((owner, app, dir.into())), ..Default::default() };
        }
        let interrupted = !focused || self.frame.is_none_or(|last| frame < last || frame - last > 1);
        if interrupted {
            self.remote = None;
            self.clear_view();
        }
        if interrupted || !self.open {
            self.selection = None;
            self.selection_origin = None;
            self.return_focus = None;
        } else if self.selection.is_none() {
            self.selection_origin = None;
        }
        self.focused = focused;
        self.frame = Some(frame);
    }

    /// Real renderer: a different login, install selection or interrupted
    /// visible visit cannot inherit the previous request/list/confirmation.
    pub fn bind_current(&mut self, state: &client::State, app: u32, dir: &Path,
        frame: u64, focused: bool) {
        let owner = state.steam_id;
        let epoch = state.launch_epoch;
        if !crate::offline_ui::cloud_live(state) || epoch == 0 || app == 0
            || dir.as_os_str().is_empty() {
            *self = Self::default();
            return;
        }
        let new_visit = !focused || !self.focused || self.bound_epoch != Some(epoch)
            || self.bound_account.as_deref() != Some(state.account.as_str())
            || !self.scope.as_ref().is_some_and(|(o,a,d)| (*o,*a,d.as_path()) == (owner,app,dir))
            || self.frame.is_none_or(|last| frame < last || frame - last > 1);
        if new_visit {
            *self = Self::default();
        }
        self.bind(owner, app, dir, frame, focused);
        if new_visit {
            self.bound_epoch = Some(epoch);
            self.bound_account = Some(state.account.clone());
            // The previously admitted turn belongs to an earlier view. Only
            // a later accepted begin can pair with this view's next request.
            self.last_turn = state.cloud_pending_readout_stamp(app)
                .or_else(|| state.cloud_readout_stamp(app))
                .map_or(0, |stamp| stamp.turn);
        } else {
            // The applied State may have retired the listing/Check before
            // the Properties event consumer receives another callback. Do not
            // leave a previous dialog armed or an orphaned Check waiting when
            // the actual current admission/readout is gone or replaced.
            let stale = match self.phase {
                Phase::Listed(_) => !state.cloud.get(&app).is_some_and(|report|
                    self.listed_current(state, report)),
                Phase::Checking => !self.checking_stamp.is_some_and(|began|
                    state.cloud_pending_readout_stamp(app).is_some_and(|current|
                        same_turn(began, current) && current.issue.is_none())),
                _ => false,
            };
            if stale {
                self.phase = Phase::Failed;
                self.selection = None;
                self.selection_origin = None;
                self.return_focus = None;
                self.checking_stamp = None;
                self.listed_stamp = None;
                self.clear_view();
                self.open = false;
                // A new explicit Check is still required. Never retry a
                // delete or invent a completion on an unrelated readout.
                self.submitted = false;
            }
        }
    }

    fn clear_view(&mut self) {
        self.visible_row = None;
        self.refresh_view = None;
        self.restore_scroll = None;
        self.reviewed_row = None;
        self.readback = None;
    }

    pub(super) fn set_open(&mut self, open: bool) {
        self.open = open;
        self.selection = None;
        self.selection_origin = None;
        self.return_focus = None;
        if !open {
            self.clear_view();
        }
    }

    pub(super) fn remember_visible_row(&mut self, file: &model::CloudFile) {
        if self.open && self.focused && self.list_identity().is_some()
            && !file.raw.is_empty()
            && !self.visible_row.as_ref().is_some_and(|anchor| anchor.raw == file.raw)
        {
            self.visible_row = RefreshAnchor::from_file(file);
        }
    }

    pub(super) fn refresh(&mut self, now: Instant) {
        let restore = self.focused && self.open && (self.list_identity().is_some() || self.submitted);
        let view = restore
            .then(|| Some((self.scope.as_ref()?.0, self.bound_epoch?)))
            .flatten()
            .map(|(owner, epoch)| RefreshView {
                owner,
                epoch,
                after_turn: self.last_turn,
                anchor: self.visible_row.take(),
                reviewed: self.reviewed_row.take(),
            });
        self.request(now);
        self.refresh_view = view;
    }

    pub(super) fn take_refresh_scroll(&mut self) -> Option<RefreshScroll> {
        self.restore_scroll.take()
    }

    /// The UI request can precede the actor's CloudSyncing event. Don't
    /// paint old aggregate values under a new, unresolved browser check.
    pub(super) fn blocks_capacity(&self, owner: u64, epoch: u64, app: u32, dir: &Path, frame: u64) -> bool {
        self.bound_epoch == Some(epoch)
            && self.scope.as_ref().is_some_and(|(o, a, d)| (*o, *a, d.as_path()) == (owner, app, dir))
            && self.frame.is_some_and(|last| frame >= last && frame - last <= 1)
            && (self.submitted || matches!(self.phase, Phase::Sent(_) | Phase::Checking | Phase::Failed))
    }

    pub(super) fn readback(&self) -> Option<(&str, Readback)> {
        self.readback.as_ref().map(|(name, result)| (name.as_str(), *result))
    }

    pub fn request(&mut self, now: Instant) {
        self.clear_view();
        self.checking_stamp=None;self.listed_stamp=None;
        self.selection = None;
        self.selection_origin = None;
        self.return_focus = None;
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
            self.clear_view();
        }
        None
    }

    pub fn started(&mut self, app: u32, now: Instant) {
        if !self.scope.as_ref().is_some_and(|s| s.1 == app) { return; }
        self.selection = None;
        self.selection_origin = None;
        self.return_focus = None;
        self.checking_stamp=None;self.listed_stamp=None;
        let requested = matches!(self.phase, Phase::Sent(deadline) if now < deadline);
        if !requested && !self.submitted {
            self.clear_view();
        }
        self.phase = if requested { Phase::Checking } else { Phase::Idle };
    }

    /// The Library event consumer must pass the current applied State, not
    /// guess a report cycle from an AppID or an arbitrary queue event.
    pub fn started_scoped(&mut self,state:&client::State,app:u32,now:Instant){
        let Some(stamp)=state.cloud_pending_readout_stamp(app).filter(|stamp|
            stamp.app_id == app && stamp.owner == state.steam_id && stamp.epoch == state.launch_epoch)
            else { return };
        self.start_with_stamp(stamp,now);
    }
    fn start_with_stamp(&mut self,stamp:client::state::CloudReadoutStamp,now:Instant){
        if stamp.epoch==0||stamp.turn==0||stamp.finished||stamp.issue.is_some()
            ||!self.scope.as_ref().is_some_and(|s|s.0==stamp.owner&&s.1==stamp.app_id){return;}
        if self.bound_epoch.is_some_and(|epoch|epoch!=stamp.epoch){
            self.scope=None;*self=Self::default();return; // fresh bind/request only
        }
        if stamp.turn<=self.last_turn{return;}
        self.bound_epoch=Some(stamp.epoch);self.last_turn=stamp.turn;
        self.started(stamp.app_id,now);
        self.checking_stamp=Some(stamp);
    }
    pub fn finished_scoped(&mut self,state:&client::State,report:&model::CloudReport){
        let Some(stamp)=state.cloud_readout_stamp(report.app_id) else{return};
        // State must have applied this report, not a late report with the same AppID.
        let current=state.cloud.get(&report.app_id).is_some_and(|r| same_report(r,report));
        if current{self.finish_with_stamp(stamp,report);}
    }
    fn finish_with_stamp(&mut self,stamp:client::state::CloudReadoutStamp,report:&model::CloudReport){
        if !stamp.finished||stamp.app_id!=report.app_id
            ||!self.checking_stamp.is_some_and(|start|start.owner==stamp.owner&&start.epoch==stamp.epoch
                &&start.app_id==stamp.app_id&&start.turn==stamp.turn){return;}
        self.finished(report);
        if matches!(self.phase,Phase::Listed(_)) {
            if stamp.issue.is_none() {
                self.listed_stamp=Some(stamp);
                if let Some(view) = self.refresh_view.take().filter(|view| {
                    stamp.owner == view.owner
                        && stamp.epoch == view.epoch
                        && stamp.turn > view.after_turn
                }) {
                    self.open = true;
                    let row = view.reviewed.as_ref().and_then(|row| row.exact_index(report))
                        .or_else(|| view.anchor.as_ref().and_then(|anchor| anchor.unique_index(report)));
                    self.restore_scroll = Some(row.map_or(RefreshScroll::Start, RefreshScroll::ReportRow));
                    self.readback = view.reviewed.map(|row| {
                        let result = Readback::from_report(&row, report);
                        (row.name, result)
                    });
                }
            } else {
                self.phase=Phase::Failed;
            }
        }
        self.refresh_view = None;
    }

    pub fn finished(&mut self, report: &model::CloudReport) {
        if !self.scope.as_ref().is_some_and(|s| s.1 == report.app_id) { return; }
        self.selection = None;
        self.selection_origin = None;
        self.return_focus = None;
        self.restore_scroll = None;
        self.readback = None;
        self.checking_stamp=None;self.listed_stamp=None;
        // Delete is followed by a Check. Surface a failed, conflicting, or changed
        // result through the normal retry UI instead of masking it with the submission hint.
        if self.submitted
            && (!report.errors.is_empty() || !report.conflicts.is_empty() || report.review_changed)
        {
            self.submitted = false;
            self.phase = Phase::Failed;
            self.clear_view();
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

    pub fn listed_current(&self, state: &client::State, report: &model::CloudReport) -> bool {
        crate::offline_ui::cloud_live(state)
            && self.bound_epoch == Some(state.launch_epoch)
            && self.scope.as_ref().is_some_and(|(owner, app, _)| *owner == state.steam_id && *app == report.app_id)
            && self.listed(report) && self.listed_stamp.is_some_and(|stamp|
                stamp.finished && stamp.issue.is_none()
                && state.cloud_readout_stamp(report.app_id).is_some_and(|now|
                    same_turn(now, stamp) && now.issue.is_none())
                && state.cloud.get(&report.app_id).is_some_and(|r| same_report(r, report)))
    }

    // egui identities are local only: the scroll belongs to this account,
    // login and exact installed copy; actionable rows additionally belong to
    // this verified readout turn and exact original file metadata.
    pub(super) fn scroll_identity(&self) -> Option<egui::Id> {
        let (owner, app, dir) = self.scope.as_ref()?;
        Some(egui::Id::new(("cloud-files", owner, self.bound_epoch?, app, dir)))
    }

    pub(super) fn list_identity(&self) -> Option<egui::Id> {
        let stamp = self.listed_stamp?;
        if !stamp.finished || stamp.issue.is_some() || self.bound_epoch != Some(stamp.epoch)
            || self.last_turn != stamp.turn || !matches!(self.phase, Phase::Listed(_))
            || !self.scope.as_ref().is_some_and(|s| s.0 == stamp.owner && s.1 == stamp.app_id)
        { return None; }
        Some(self.scroll_identity()?.with(("readout", stamp.turn)))
    }

    // Called only for already-admitted displayed rows; the cached duplicate
    // names avoid scanning the full file list for every painted row. choose()
    // and confirm() independently recheck exact identity on the actual action.
    pub(super) fn displayed_row_selectable(&self, file: &model::CloudFile) -> bool {
        !file.raw.is_empty() && !file.name.is_empty()
            && matches!(&self.phase, Phase::Listed(snapshot)
                if !snapshot.ambiguous_display_names.contains(&file.name))
    }

    pub(super) fn choose(&mut self, report: &model::CloudReport, pick: Selection, origin: egui::Id) -> bool {
        if !self.open || !self.focused || self.frame != Some(pick.frame)
            || self.selection.is_some() || !self.listed(report) || !report.conflicts.is_empty()
            || !report.errors.is_empty() || pick.names.is_empty()
        { return false; }
        let exact = if let [raw] = pick.names.as_slice() { single_selectable(report, raw) }
            else { report.files.iter().map(|f| &f.raw).eq(&pick.names) };
        let Some(scope) = self.list_identity().filter(|_| exact) else { return false; };
        self.selection_origin = Some((scope, origin, pick.frame));
        self.return_focus = None;
        self.selection = Some(pick);
        true
    }

    pub(super) fn cancel_selection(&mut self, frame: u64) {
        let pick = self.selection.take();
        let origin = self.selection_origin.take();
        self.return_focus = None;
        if let (Some(pick), Some((scope, id, opened))) = (pick, origin)
            && self.open && self.focused && pick.frame == opened
            && self.list_identity() == Some(scope) && self.frame == Some(frame)
        {
            self.return_focus = Some((scope, id, frame));
        }
    }

    pub(super) fn take_return_focus(&mut self, id: egui::Id, frame: u64) -> bool {
        let Some((scope, origin, closed)) = self.return_focus else { return false; };
        if self.list_identity() != Some(scope) || !self.open || !self.focused
            || frame < closed || frame.saturating_sub(closed) > 1
        {
            self.return_focus = None;
            return false;
        }
        if id != origin || frame == closed || self.frame != Some(frame) { return false; }
        self.return_focus = None;
        true
    }

    pub fn confirm(&mut self, report: &model::CloudReport, frame: u64) -> Option<Vec<String>> {
        self.selection_origin = None;
        self.return_focus = None;
        let pick = self.selection.take()?;
        let contiguous = self.frame.is_some_and(|last| frame >= last && frame - last <= 1);
        // An unpaired legacy list can be displayed, but cannot authorize
        // writes. Require the exact completed owner/login/app/readout turn.
        if !self.listed_stamp.is_some_and(|stamp|stamp.finished&&stamp.issue.is_none()
            &&self.bound_epoch==Some(stamp.epoch)&&self.last_turn==stamp.turn
            &&self.scope.as_ref().is_some_and(|s|s.0==stamp.owner&&s.1==stamp.app_id)){
            self.phase=Phase::Failed;return None;
        }
        if !self.open || !self.focused || !contiguous || !self.listed(report) || frame <= pick.frame
            || !report.conflicts.is_empty() || !report.errors.is_empty() || pick.names.is_empty()
        {
            return None;
        }
        let matches = if let [raw] = pick.names.as_slice() {
            single_selectable(report, raw)
        } else {
            report.files.iter().map(|f| &f.raw).eq(&pick.names)
        };
        if !matches { return None; }
        // Keep only the reviewed row for a later explicit Check. The raw key
        // returned to the existing command path remains entirely unchanged.
        self.reviewed_row = if let [raw] = pick.names.as_slice() {
            report.files.iter().find(|file| file.raw == *raw).map(ListedFile::from_file)
        } else {
            None
        };
        self.readback = None;
        self.phase = Phase::Idle;
        self.submitted = true;
        Some(pick.names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m49s_returned_cloud_browser_anchors_only_its_fresh_directory_listing() {
        use client::{Command, Link, State, state::Phase as Login};

        let mut state = State::default();
        state.phase = Login::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 1;
        state.account = "fixture-a".into();
        state.launch_epoch = 2;

        let mut b = Browser::default();
        let now = Instant::now();
        let a = Path::new("/synthetic/app-a");
        let b_dir = Path::new("/synthetic/app-b");
        let sibling = Path::new("/synthetic/app-a-other-directory");
        let report = sample();
        let rows = report.files.clone();

        b.bind_current(&state, 10, a, 1, true);
        let Command::BrowsePropertiesFiles(first) = b.browse(now).unwrap() else { unreachable!() };
        b.receive_test_remote(&state, &first, &rows, now);
        b.toggle_remote();
        b.remember_remote_row(&rows[0]);
        let Command::BrowsePropertiesFiles(old_a) = b.browse(now).unwrap() else { unreachable!() };

        b.bind_current(&state, 20, b_dir, 2, true);
        let Command::BrowsePropertiesFiles(old_b) = b.browse(now).unwrap() else { unreachable!() };
        b.bind_current(&state, 10, sibling, 3, true);
        let Command::BrowsePropertiesFiles(old_dir) = b.browse(now).unwrap() else { unreachable!() };
        b.bind_current(&state, 10, a, 4, true);
        let Command::BrowsePropertiesFiles(returned) = b.browse(now).unwrap() else { unreachable!() };

        for stale in [&old_a, &old_b, &old_dir] {
            b.receive_test_remote(&state, stale, &rows, now);
            b.remote_receipt(&state, stale, &None, now);
            assert!(b.remote_rows().is_none() && !b.remote_failed());
            assert!(b.remote_wait(now).is_some());
        }
        b.receive_test_remote(&state, &returned, &rows, now);
        assert_eq!(b.remote_rows().unwrap().0, returned.number());
        assert!(b.list_identity().is_none() && b.selection.is_none());
        let _ = b.take_remote_scroll();
        b.toggle_remote();
        b.remember_remote_row(&rows[0]);

        let Command::BrowsePropertiesFiles(refresh) = b.browse(now).unwrap() else { unreachable!() };
        let mut reordered = rows.clone();
        reordered.swap(0, 1);
        reordered[1].size += 5;
        b.receive_test_remote(&state, &refresh, &reordered, now);
        let (_, expanded, fresh_rows) = b.remote_rows().unwrap();
        assert!(expanded);
        let index = b.take_remote_scroll().expect("keep the freshly selected display anchor");
        assert_eq!(index, 1);
        assert_eq!(fresh_rows[index].raw, rows[0].raw);
        assert_eq!(fresh_rows[index].size, rows[0].size + 5);
        assert!(b.take_remote_scroll().is_none(), "the scroll request is consumed once");

        // Even a delayed failure must not turn the newly displayed result back
        // into a retry or mint any action from a display-only row.
        b.remote_receipt(&state, &returned, &None, now);
        assert_eq!(b.remote_rows().unwrap().0, refresh.number());
        assert!(!b.remote_failed() && b.list_identity().is_none() && b.selection.is_none());
        assert!(b.confirm(&report, 5).is_none());
    }

    #[test]
    fn m50e_closed_props_returns_only_a_fresh_raw_display_anchor() {
        use client::{Command, Link, State, state::Phase as Login};
        fn signed(owner: u64, epoch: u64, account: &str) -> State {
            let mut s = State::default();
            s.phase = Login::LoggedIn;
            s.link = Link::Online;
            s.steam_id = owner;
            s.launch_epoch = epoch;
            s.account = account.into();
            s
        }
        fn begin(b: &mut Browser, now: Instant) -> client::cloud::BrowseTicket {
            assert!(b.needs_browse());
            let Command::BrowsePropertiesFiles(t) = b.browse(now).unwrap() else { panic!("not Browse") };
            assert!(!b.needs_browse());
            t
        }
        let now = Instant::now();
        let source = Path::new("/synthetic/return-a");
        let sibling = Path::new("/synthetic/return-b");
        let report = sample();
        let rows = report.files.clone();
        let state = signed(1,2,"fixture-a");
        let old = || {
            let mut original = Browser::default();
            original.bind_current(&state, 10, source, 1, true);
            let ticket = begin(&mut original, now);
            original.receive_test_remote(&state, &ticket, &rows, now);
            original.toggle_remote();
            original.remember_remote_row(&rows[0]);
            let anchor = original.return_view(&state).expect("closed view has only display position");
            (ticket, anchor)
        };
        let (prior, anchor) = old();
        let mut returned = Browser::default();
        returned.bind_current(&state, 10, source, 3, true);
        returned.restore_return_view(&state, Some(anchor));
        assert!(returned.remote_rows().is_none() && returned.selection.is_none());
        let fresh = begin(&mut returned, now);
        assert_ne!(prior.number(), fresh.number());
        returned.receive_test_remote(&state, &prior, &rows, now);
        returned.remote_receipt(&state, &prior, &None, now);
        assert!(returned.remote_rows().is_none() && returned.remote_wait(now).is_some());
        assert!(returned.take_remote_scroll().is_none());
        assert!(returned.confirm(&report, 5).is_none());
        let mut reordered = rows.clone();
        reordered.swap(0,1);
        reordered[1].size += 19;
        returned.receive_test_remote(&state, &fresh, &reordered, now);
        let (n, expanded, read) = returned.remote_rows().unwrap();
        assert_eq!(n, fresh.number());
        assert!(expanded);
        assert_eq!(returned.take_remote_scroll(), Some(1));
        assert_eq!(read[1].raw, rows[0].raw);
        assert!(returned.take_remote_scroll().is_none());
        assert!(returned.list_identity().is_none() && returned.selection.is_none());
        assert!(returned.confirm(&report, 5).is_none());
        assert!(!returned.management_current(&state, now));
        for (owner, epoch, account, app, dir) in [
            (2, 2, "fixture-a", 10, source),
            (1, 3, "fixture-a", 10, source),
            (1, 2, "fixture-b", 10, source),
            (1, 2, "fixture-a", 11, source),
            (1, 2, "fixture-a", 10, sibling),
        ] {
            let (prior, anchor) = old();
            let target = signed(owner, epoch, account);
            let mut other = Browser::default();
            other.bind_current(&target, app, dir, 3, true);
            other.restore_return_view(&target, Some(anchor));
            let fresh = begin(&mut other, now);
            other.receive_test_remote(&target, &prior, &rows, now);
            assert!(other.remote_rows().is_none());
            other.receive_test_remote(&target, &fresh, &rows, now);
            let (_, expanded, _) = other.remote_rows().unwrap();
            assert!(!expanded);
            assert!(other.take_remote_scroll().is_none() && other.selection.is_none());
            assert!(other.confirm(&report, 5).is_none());
        }
        // Even in the same scope, a failed, missing or ambiguous receipt is
        // not evidence of the previous raw position.
        for variant in 0..3 {
            let (_, anchor) = old();
            let mut other = Browser::default();
            other.bind_current(&state, 10, source, 3, true);
            other.restore_return_view(&state, Some(anchor));
            let f = begin(&mut other, now);
            let mut data = rows.clone();
            if variant == 0 {
                other.remote_receipt(&state, &f, &None, now);
                assert!(other.remote_failed());
            } else {
                if variant == 1 { data.remove(0); }
                if variant == 2 { data.push(rows[0].clone()); }
                other.receive_test_remote(&state, &f, &data, now);
            }
            assert!(other.take_remote_scroll().is_none() && other.selection.is_none());
            assert!(other.confirm(&report, 5).is_none());
            assert!(!other.needs_browse(), "failed or ambiguous reply must not auto-loop");
        }
    }

    #[test]
    fn m50e_fresh_focus_return_retires_inflight_remote_ticket() {
        use client::{Command, Link, State, state::Phase as Login};
        let mut state = State::default();
        state.phase = Login::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 1;
        state.launch_epoch = 7;
        state.account = "fixture-focus".into();
        let now = Instant::now();
        let path = Path::new("/synthetic/return-focus");
        let rows = sample().files;
        let mut b = Browser::default();
        b.bind_current(&state, 10, path, 1, true);
        assert!(b.needs_browse());
        let Command::BrowsePropertiesFiles(old) = b.browse(now).unwrap() else { panic!() };
        b.bind_current(&state, 10, path, 2, false);
        b.receive_test_remote(&state, &old, &rows, now);
        assert!(b.remote_rows().is_none());
        b.bind_current(&state, 10, path, 3, true);
        assert!(b.needs_browse());
        let Command::BrowsePropertiesFiles(new) = b.browse(now).unwrap() else { panic!() };
        b.receive_test_remote(&state, &old, &rows, now);
        assert!(b.remote_rows().is_none());
        b.receive_test_remote(&state, &new, &rows, now);
        assert_eq!(b.remote_rows().unwrap().0, new.number());
        assert!(!b.needs_browse() && b.list_identity().is_none() && b.selection.is_none());
    }


    #[test]
    fn m50e_account_text_rebind_cannot_relabel_an_old_view_or_receipt() {
        use client::{Command, Link, State, state::Phase as Login};
        let mut state = State::default();
        state.phase = Login::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 1;
        state.launch_epoch = 2;
        state.account = "fixture-a".into();
        let now = Instant::now();
        let path = Path::new("/synthetic/return-account");
        let rows = sample().files;
        let mut b = Browser::default();
        b.bind_current(&state, 10, path, 1, true);
        let Command::BrowsePropertiesFiles(first) = b.browse(now).unwrap() else { panic!() };
        b.receive_test_remote(&state, &first, &rows, now);
        b.toggle_remote();
        b.remember_remote_row(&rows[0]);
        assert!(b.return_view(&state).is_some());
        state.account = "fixture-b".into();
        assert!(b.return_view(&state).is_none(), "cannot stamp a prior account as current");
        b.bind_current(&state, 10, path, 2, true);
        assert!(b.needs_browse());
        let Command::BrowsePropertiesFiles(second) = b.browse(now).unwrap() else { panic!() };
        state.account = "fixture-c".into();
        b.receive_test_remote(&state, &second, &rows, now);
        assert!(b.remote_rows().is_none(), "old account receipt cannot publish before next bind");
        b.bind_current(&state, 10, path, 3, true);
        assert!(b.needs_browse());
        let Command::BrowsePropertiesFiles(third) = b.browse(now).unwrap() else { panic!() };
        b.receive_test_remote(&state, &second, &rows, now);
        assert!(b.remote_rows().is_none());
        b.receive_test_remote(&state, &third, &rows, now);
        assert_eq!(b.remote_rows().unwrap().0, third.number());
    }


    fn sample() -> model::CloudReport {
        model::CloudReport {
            app_id: 10, finished: 1337, cloud_files: 2,
            files: ["prefix//one", "prefix/two"].map(|name| model::CloudFile {
                raw: name.into(), name: name.replace("//", "/"), ..Default::default()
            }).into(),
            ..Default::default()
        }
    }

    #[test]
    fn w43_properties_size_badge_does_not_change_file_listing_identity() {
        let mut report = sample();
        report.files[0] = serde_json::from_str(
            r#"{"raw":"prefix//one","name":"prefix/one","size":0,"time":0}"#,
        ).unwrap();
        let snapshot = ListingSnapshot::from_report(&report);
        assert_eq!(file_size_label(&report.files[0]), "\u{2014}");
        report.files[0].size_reported = true;
        assert_eq!(file_size_label(&report.files[0]), ui::bytes(0));
        let json = serde_json::to_string(&report.files[0]).unwrap();
        let decoded: model::CloudFile = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.reported_size(), Some(0));
        assert!(snapshot.matches(&report), "presence alone is not a different delete target");

        report.files[1].size = 17;
        assert_eq!(file_size_label(&report.files[1]), ui::bytes(17));
        assert!(!snapshot.matches(&report), "the existing numeric metadata check remains");
    }

    fn stamp(epoch:u64,turn:u64,finished:bool)->client::state::CloudReadoutStamp{
        // Completing a file list does not prove that a quota read ran.
        client::state::CloudReadoutStamp {
            owner: 1,
            epoch,
            app_id: 10,
            turn,
            finished,
            issue: None,
            quota_read: 0,
            quota_finished: false,
            quota_limit: None,
        }
    }
    fn selected() -> Browser {
        let mut b = Browser::default();
        let now = Instant::now();
        // Synthetic managed fixture still binds the same authenticated
        // owner/epoch; preserve all original receipt and review assertions.
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 1;
        state.launch_epoch = 1;
        state.account = "fixture".into();
        b.bind_current(&state, 10, Path::new("/a"), 4, true);
        b.request(now);
        let start=stamp(1,1,false);
        b.start_with_stamp(start,now);
        b.finish_with_stamp(client::state::CloudReadoutStamp{finished:true,..start},&sample());
        b.open = true;
        b.selection = Some(Selection { names: vec!["prefix//one".into()], label: "one".into(), frame: 4 });
        b
    }

    #[test]
    fn w14_browser_late_epoch_or_turn_cannot_confirm_write(){
        let now=Instant::now();let mut b=Browser::default();
        b.bind(1,10,Path::new("/a"),4,true);b.request(now);
        b.start_with_stamp(stamp(2,8,false),now);
        for old in [stamp(1,8,true),stamp(2,7,true),stamp(2,9,true)]{
            b.finish_with_stamp(old,&sample());assert!(!b.listed(&sample()));
        }
        b.finish_with_stamp(stamp(2,8,true),&sample());
        assert!(b.listed(&sample()));
        b.open=true;b.selection=Some(Selection{names:vec!["prefix//one".into()],label:"one".into(),frame:4});
        assert!(b.confirm(&sample(),5).is_some());
        b.request(now);b.started(10,now);b.finished(&sample());
        b.open=true;b.selection=Some(Selection{names:vec!["prefix//one".into()],label:"one".into(),frame:4});
        assert!(b.confirm(&sample(),5).is_none());
        b.request(now);b.start_with_stamp(stamp(3,10,false),now);
        assert!(b.scope.is_none());assert!(!b.listed(&sample()));
    }
    #[test]
    fn w33_m416_cloud_listing_does_not_forge_quota_evidence() {
        use client::{Event, Link, cloud::CloudCapacitySource};

        let app_id = 10;
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 1;
        state.launch_epoch = 2;
        state.link = Link::Online;
        state.apps = Some(std::collections::BTreeMap::from([(
            app_id,
            model::OwnedApp {
                app_id,
                cloud: Some(model::CloudConfig {
                    quota: 0,
                    max_files: 5,
                    save_files: vec![],
                    root_overrides: vec![],
                }),
                ..Default::default()
            },
        )]));
        let mut report = sample();
        // This fixture represents a complete remote listing of two empty files.
        for file in &mut report.files { file.size_reported = true; }
        let completion = Event::CloudReport { report: report.clone(), held_launch: None };

        for (read, limit) in [(8, Some(1024)), (9, Some(0)), (0, None)] {
            let mut browser = Browser::default();
            let now = Instant::now();
            browser.bind(1, app_id, Path::new("/a"), 4, true);
            browser.request(now);
            state.apply(&Event::CloudSyncing { app_id });
            if read != 0 {
                state.apply(&Event::CloudQuotaReadStarted { owner: 1, epoch: 2, app_id, read });
            }
            browser.started_scoped(&state, app_id, now);
            state.apply(&completion);
            browser.finished_scoped(&state, &report);
            assert!(browser.listed(&report));
            let pending = state.cloud_capacity(app_id);
            assert_eq!(pending.used, Some(0));
            assert_eq!((pending.limit, pending.limit_source), (None, CloudCapacitySource::Unknown));

            // A stale or unpaired quota finish must not become a real zero.
            state.apply(&Event::CloudQuotaReadFinished {
                owner: 1, epoch: 2, app_id, read: 7, limit: Some(0),
            });
            assert!(!state.cloud_readout_stamp(app_id).unwrap().quota_finished);
            if read != 0 {
                state.apply(&Event::CloudQuotaReadFinished { owner: 1, epoch: 2, app_id, read, limit });
            }
            let capacity = state.cloud_capacity(app_id);
            assert_eq!(capacity.limit, limit);
            assert_eq!(
                capacity.limit_source,
                if limit.is_some() { CloudCapacitySource::Measured } else { CloudCapacitySource::Unknown },
            );
        }
    }

    #[test]
    fn w53_cloud_browse_separates_remote_list_from_local_scan_and_foreign_read() {
        use client::{Event, Link, State, state::Phase as Login};
        let mut state = State::default();
        state.phase = Login::LoggedIn; state.link = Link::Online; state.steam_id = 1;
        state.account = "fixture".into(); state.launch_epoch = 2;
        let (mut b, now) = (Browser::default(), Instant::now());
        // No directory is opened by Browse; only the separate Manage can capture a copy.
        let gone = Path::new("/synthetic/nonexistent/save-subdir");
        b.bind_current(&state, 10, gone, 1, true);
        let client::Command::BrowsePropertiesFiles(old) = b.browse(now).unwrap() else { panic!("not a remote read") };
        let client::Command::BrowsePropertiesFiles(current) = b.browse(now).unwrap() else { panic!("not a remote read") };
        let report = sample();
        let items = Some(std::sync::Arc::new(report.files.clone()));
        state.apply(&Event::CloudSyncing { app_id: 10 });
        b.started_scoped(&state, 10, now);
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        b.finished_scoped(&state, &report);
        b.remote_receipt(&state, &old, &items, now);
        assert!(b.remote_rows().is_none() && !b.listed_current(&state, &report));
        b.remote_receipt(&state, &current, &items, now);
        assert_eq!(b.remote_rows().unwrap().2.len(), report.files.len());
        assert!(!b.management_current(&state, now) && b.list_identity().is_none() && b.selection.is_none());
        b.bind_current(&state, 20, Path::new("/synthetic/other"), 2, true);
        b.bind_current(&state, 10, gone, 3, true);
        b.remote_receipt(&state, &current, &items, now);
        assert!(b.remote_rows().is_none());
        let client::Command::BrowsePropertiesFiles(lost) = b.browse(now).unwrap() else { unreachable!() };
        b.bind_current(&state, 10, gone, 4, false);
        b.remote_receipt(&state, &lost, &items, now);
        assert!(b.remote_rows().is_none());
        b.bind_current(&state, 10, gone, 5, true);
        let client::Command::BrowsePropertiesFiles(expired) = b.browse(now).unwrap() else { unreachable!() };
        b.remote_receipt(&state, &expired, &items, now + Duration::from_secs(15));
        assert!(b.remote_wait(now + Duration::from_secs(15)).is_none() && b.remote_failed());
    }

    #[test]
    fn w53_m44b_remote_retry_keeps_only_unresolved_review_readback() {
        use client::{Command, Link, State, state::Phase as Login};
        use std::sync::Arc;

        let mut state = State::default();
        state.phase = Login::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 1;
        state.account = "fixture".into();
        state.launch_epoch = 1;
        let now = Instant::now();
        let dir = Path::new("/a");
        let report = sample();

        for (timeout, replaced) in [(false, false), (true, true)] {
            let mut b = selected();
            b.remember_visible_row(&report.files[1]);
            // Stage synthetic review evidence; never dispatch the returned key.
            assert_eq!(b.confirm(&report, 5).unwrap(), ["prefix//one"]);
            let Command::BrowsePropertiesFiles(old) = b.browse(now).unwrap() else { unreachable!() };
            let retry_at = if timeout {
                let expired = now + Duration::from_secs(12);
                assert!(b.remote_wait(expired).is_none());
                expired
            } else {
                b.remote_receipt(&state, &old, &None, now);
                now
            };
            assert!(b.remote_failed() && b.remote_readback().is_none());
            let Command::BrowsePropertiesFiles(retry) = b.browse(retry_at).unwrap() else { unreachable!() };
            assert_ne!(old.number(), retry.number());

            let old_rows = Some(Arc::new(report.files.clone()));
            b.remote_receipt(&state, &old, &old_rows, retry_at);
            assert!(b.remote_rows().is_none() && b.remote_readback().is_none());
            let mut rows = report.files.clone();
            rows.swap(0, 1);
            if replaced {
                rows[1].size += 1;
                rows[1].time += 1;
            }
            let rows = Some(Arc::new(rows));
            b.remote_receipt(&state, &retry, &rows, retry_at);
            let expected = if replaced { Readback::Unverified } else { Readback::Present };
            assert_eq!(b.remote_readback(), Some(("prefix/one", expected)));
            assert_eq!(b.take_remote_scroll(), Some(if replaced { 0 } else { 1 }));
            assert_eq!(b.take_remote_scroll(), None);
            assert!(b.list_identity().is_none() && b.selection.is_none());
            assert!(b.confirm(&report, 6).is_none(), "display readback is never a command");

            // After a successful read, another refresh has no pending review.
            let Command::BrowsePropertiesFiles(next) = b.browse(retry_at).unwrap() else { unreachable!() };
            b.remote_receipt(&state, &next, &rows, retry_at);
            assert!(b.remote_readback().is_none());
        }

        // Retrying under a new login cannot restore the former review.
        let mut b = selected();
        assert!(b.confirm(&report, 5).is_some());
        let Command::BrowsePropertiesFiles(old) = b.browse(now).unwrap() else { unreachable!() };
        b.remote_receipt(&state, &old, &None, now);
        state.launch_epoch = 2;
        b.bind_current(&state, 10, dir, 5, true);
        let Command::BrowsePropertiesFiles(new) = b.browse(now).unwrap() else { unreachable!() };
        b.receive_test_remote(&state, &new, &report.files, now);
        assert!(b.remote_rows().is_some() && b.remote_readback().is_none());
        assert!(b.take_remote_scroll().is_none() && b.list_identity().is_none());
    }

    #[test]
    fn m47r_read_only_retry_returns_to_its_own_page_anchor_after_failed_refresh() {
        use client::{Command, Link, State, state::Phase as Login};
        use std::sync::Arc;

        let mut state = State::default();
        state.phase = Login::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 1;
        state.account = "fixture-a".into();
        state.launch_epoch = 2;
        let dir = Path::new("/synthetic/nonexistent/no-local-scan");
        let now = Instant::now();
        let mut b = Browser::default();
        b.bind_current(&state, 10, dir, 1, true);
        let Command::BrowsePropertiesFiles(original) = b.browse(now).unwrap() else { unreachable!() };
        let report = sample();
        let rows: Vec<_> = (0..480).map(|i| model::CloudFile {
            raw: format!("fixture//campaign/{i}/save.dat"),
            name: format!("fixture/campaign/{i}/save.dat"),
            size: 7 + i,
            time: 17 + i,
            size_reported: true,
        }).collect();
        b.receive_test_remote(&state, &original, &rows, now);
        assert!(!b.remote_rows().unwrap().1, "a new visit starts collapsed");
        b.toggle_remote();
        assert!(b.remote_rows().unwrap().1);
        b.remember_remote_row(&rows[353]);

        let refresh = now + Duration::from_secs(1);
        let Command::BrowsePropertiesFiles(failed) = b.browse(refresh).unwrap() else { unreachable!() };
        assert!(b.remote_rows().is_none() && b.take_remote_scroll().is_none());
        assert!(b.remote_wait(refresh).is_some());
        b.remote_receipt(&state, &failed, &None, refresh);
        assert!(b.remote_failed() && b.remote_wait(refresh).is_none());
        assert!(b.remote_rows().is_none(), "a list failure is not an empty successful list");
        let Command::BrowsePropertiesFiles(retry) = b.browse(refresh).unwrap() else { unreachable!() };
        assert_ne!(failed.number(), retry.number());
        b.receive_test_remote(&state, &failed, &rows, refresh);
        assert!(b.remote_rows().is_none() && b.remote_wait(refresh).is_some());
        let mut current = rows.clone();
        current[353].time += 81;
        current[353].size += 1;
        current.rotate_left(235);
        // An unrelated raw key may have the same display name. Only the real
        // anchor gets moved back to this visit's viewport, including new metadata.
        current[0].name = current[118].name.clone();
        b.remote_receipt(&state, &retry, &Some(Arc::new(current.clone())), refresh);
        let (number, expanded, accepted) = b.remote_rows().unwrap();
        assert_eq!(number, retry.number());
        assert!(expanded && !b.remote_failed() && b.remote_wait(refresh).is_none());
        let index = b.take_remote_scroll().expect("the exact raw anchor survived the retry");
        assert_eq!(index, 118);
        assert_eq!(accepted[index].raw, rows[353].raw);
        assert_eq!(accepted[index].time, rows[353].time + 81);
        assert!(b.take_remote_scroll().is_none());
        assert!(b.remote_readback().is_none() && b.selection.is_none() && !b.submitted);
        assert!(b.list_identity().is_none() && !b.management_current(&state, refresh));
        assert!(b.confirm(&report, 1).is_none(), "the returned remote row is not write authority");

        // A superseded failure must not replace the displayed result.
        b.remote_receipt(&state, &failed, &None, refresh);
        assert_eq!(b.remote_rows().unwrap().0, retry.number());
        let Command::BrowsePropertiesFiles(empty) = b.browse(refresh).unwrap() else { unreachable!() };
        b.receive_test_remote(&state, &empty, &[], refresh);
        assert!(b.remote_rows().unwrap().2.is_empty() && !b.remote_failed());
        assert!(b.remote_wait(refresh).is_none() && b.take_remote_scroll().is_none());
    }

    #[test]
    fn m47r_read_only_retry_retires_rows_anchor_and_loading_on_account_or_back() {
        use client::{Command, Link, State, state::Phase as Login};

        // Exercise an owner change with unchanged epoch, same-account login
        // replacement, actual blur, and a frame gap after leaving Properties.
        for (owner, epoch, break_frame, focused) in [
            (2, 2, 2, true), (1, 3, 2, true), (1, 2, 2, false), (1, 2, 9, true),
        ] {
            let mut state = State::default();
            state.phase = Login::LoggedIn;
            state.link = Link::Online;
            state.steam_id = 1;
            state.account = "fixture-a".into();
            state.launch_epoch = 2;
            let dir = Path::new("/synthetic/nonexistent/same-app-same-dir");
            let now = Instant::now();
            let mut b = Browser::default();
            b.bind_current(&state, 10, dir, 1, true);
            let Command::BrowsePropertiesFiles(first) = b.browse(now).unwrap() else { unreachable!() };
            let report = sample();
            b.receive_test_remote(&state, &first, &report.files, now);
            b.toggle_remote();
            b.remember_remote_row(&report.files[1]);
            let Command::BrowsePropertiesFiles(failed) = b.browse(now).unwrap() else { unreachable!() };
            b.remote_receipt(&state, &failed, &None, now);
            let Command::BrowsePropertiesFiles(old_retry) = b.browse(now).unwrap() else { unreachable!() };
            assert!(b.remote_wait(now).is_some());

            state.steam_id = owner;
            state.launch_epoch = epoch;
            state.account = if owner == 1 { "fixture-a" } else { "fixture-b" }.into();
            b.bind_current(&state, 10, dir, break_frame, focused);
            assert!(b.remote_rows().is_none() && b.remote_wait(now).is_none(),
                "new account/visit must retire the old in-flight retry");
            assert!(!b.remote_failed() && b.take_remote_scroll().is_none());
            if !focused {
                assert!(b.browse(now).is_none(), "a blurred window cannot browse");
            }

            b.bind_current(&state, 10, dir, break_frame + 1, true);
            b.receive_test_remote(&state, &old_retry, &report.files, now);
            assert!(b.remote_rows().is_none());
            let Command::BrowsePropertiesFiles(current) = b.browse(now).unwrap() else { unreachable!() };
            b.remote_receipt(&state, &old_retry, &None, now);
            assert!(!b.remote_failed() && b.remote_wait(now).is_some());
            // Can have the same path under the new visit without inheriting
            // old viewport/expanded state or the previous comparison intent.
            let fresh = vec![report.files[1].clone()];
            b.receive_test_remote(&state, &current, &fresh, now);
            let (number, expanded, rows) = b.remote_rows().unwrap();
            assert_eq!(number, current.number());
            assert!(!expanded && rows.len() == 1 && rows[0].raw == fresh[0].raw);
            assert!(b.take_remote_scroll().is_none() && b.remote_readback().is_none());
            assert!(b.selection.is_none() && !b.submitted && b.list_identity().is_none());
            assert!(b.confirm(&report, break_frame + 1).is_none());
        }
    }


    #[test]
    fn w48_browser_current_visit_requires_new_applied_turn_and_same_account() {
        use client::{Event,Link,State,state::Phase};
        let mut state=State::default();
        state.phase=Phase::LoggedIn; state.link=Link::Online; state.steam_id=1;
        state.account="fixture".into(); state.launch_epoch=2;
        let mut b=Browser::default();
        let now=Instant::now();
        let report=sample();
        state.apply(&Event::CloudSyncing { app_id: 10 });
        b.bind_current(&state,10,Path::new("/a"),1,true);
        b.request(now);
        b.started_scoped(&state,10,now); // older turn, before current visit
        state.apply(&Event::CloudReport { report:report.clone(),held_launch:None });
        b.finished_scoped(&state,&report);
        assert!(!b.listed_current(&state,&report));
        b.request(now);
        state.apply(&Event::CloudSyncing { app_id: 10 });
        b.started_scoped(&state,10,now);
        state.apply(&Event::CloudReport { report:report.clone(),held_launch:None });
        let mut stale=report.clone(); stale.cloud_bytes=81;
        b.finished_scoped(&state,&stale);
        assert!(!b.listed_current(&state,&report));
        b.finished_scoped(&state,&report);
        assert!(b.listed_current(&state,&report));
        b.bind_current(&state,20,Path::new("/b"),2,true);
        assert!(!b.listed_current(&state,&report));
        b.bind_current(&state,10,Path::new("/a"),3,true);
        assert!(!b.listed_current(&state,&report));
        state.apply(&Event::LaunchEpoch { owner:1,epoch:3 });
        b.bind_current(&state,10,Path::new("/a"),4,true);
        assert!(!b.listed_current(&state,&report) && b.selection.is_none());
    }

    #[test]
    fn w52_same_scope_lost_or_replaced_readout_retires_list_and_pending_confirmation() {
        use client::{Event, Link, State, state::Phase as SessionPhase};
        let mut state = State::default();
        state.phase = SessionPhase::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 1;
        state.account = "fixture".into();
        state.launch_epoch = 2;
        let mut b = Browser::default();
        let now = Instant::now();
        let report = sample();
        b.bind_current(&state, 10, Path::new("/synthetic"), 1, true);
        b.request(now);
        state.apply(&Event::CloudSyncing { app_id: 10 });
        b.started_scoped(&state, 10, now);
        b.bind_current(&state, 10, Path::new("/synthetic"), 2, true);
        assert!(matches!(b.phase, Phase::Checking));
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        b.finished_scoped(&state, &report);
        b.bind_current(&state, 10, Path::new("/synthetic"), 3, true);
        assert!(b.listed_current(&state, &report));
        b.open = true;
        b.selection = Some(Selection { names: vec![report.files[0].raw.clone()], label: "synthetic".into(), frame: 3 });

        // A current live check started in State, but the old browser event
        // was not seen. Same owner, app, install, login and contiguous frame
        // must not retain the previous confirmation or current list.
        state.apply(&Event::CloudSyncing { app_id: 10 });
        b.bind_current(&state, 10, Path::new("/synthetic"), 4, true);
        assert!(b.failed() && !b.open && b.selection.is_none());
        assert!(!b.listed_current(&state, &report));
        assert!(b.confirm(&report, 5).is_none());
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        b.finished_scoped(&state, &report);
        assert!(b.failed(), "other turn completion cannot resurrect old list");

        // Genuine new check, same account, then the pending readout retires
        // without an admitted browser completion. Show retry rather than
        // an unbounded checking phase; a late event cannot rearm it.
        b.request(now);
        state.apply(&Event::CloudSyncing { app_id: 10 });
        b.started_scoped(&state, 10, now);
        b.bind_current(&state, 10, Path::new("/synthetic"), 5, true);
        assert!(matches!(b.phase, Phase::Checking));
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        b.bind_current(&state, 10, Path::new("/synthetic"), 6, true);
        assert!(b.failed() && b.checking_stamp.is_none());
        b.finished_scoped(&state, &report);
        assert!(b.failed() && !b.listed_current(&state, &report));
        b.request(now);
        state.apply(&Event::CloudSyncing { app_id: 10 });
        b.started_scoped(&state, 10, now);
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        b.finished_scoped(&state, &report);
        assert!(b.listed_current(&state, &report));
        let new_user = State::default();
        b.bind_current(&new_user, 10, Path::new("/synthetic"), 7, true);
        assert!(b.scope.is_none() && !b.open && !b.listed_current(&new_user, &report));
    }

    #[test]
    fn w52_individual_command_refuses_identical_display_path_even_with_distinct_raw_keys() {
        let mut report = sample();
        report.files[1].raw = "prefix/one".into();
        report.files[1].name = report.files[0].name.clone();
        assert!(!single_selectable(&report, "prefix//one"));
        assert!(!single_selectable(&report, "prefix/one"));
        let now = Instant::now();
        let mut b = Browser::default();
        b.bind(1, 10, Path::new("/synthetic"), 4, true);
        b.request(now);
        b.start_with_stamp(stamp(1,1,false),now);
        b.finish_with_stamp(stamp(1,1,true), &report);
        assert!(b.listed(&report), "both genuine raw rows are still visible");
        assert!(report.files.iter().all(|file| !b.displayed_row_selectable(file)));
        b.open = true;
        b.selection = Some(Selection { names: vec!["prefix//one".into()], label: "synthetic".into(), frame: 4 });
        assert!(b.confirm(&report, 5).is_none());
        assert!(b.selection.is_none() && !b.submitted && b.listed(&report));
        // A deliberate all-file review names both exact original keys. No
        // change to that existing full-set gate; never silently deduplicate.
        b.selection = Some(Selection { names: report.files.iter().map(|file| file.raw.clone()).collect(),
            label: "all synthetic".into(), frame: 5 });
        b.bind(1, 10, Path::new("/synthetic"), 5, true);
        assert_eq!(b.confirm(&report, 6).unwrap(), ["prefix//one", "prefix/one"]);

        // Same basename at two different displayed paths is not ambiguous.
        report.files[1].raw = "other/one".into();
        report.files[1].name = "other/one".into();
        assert!(single_selectable(&report, "prefix//one"));
        assert!(single_selectable(&report, "other/one"));
        assert!(!single_selectable(&report, "prefix/one"));
    }

    #[test]
    fn w52_cloud_list_identity_and_cancel_focus_are_exact_and_single_use() {
        let mut browser = selected();
        browser.selection = None;
        let report = sample();
        let scope = browser.list_identity().unwrap();
        let row = file_row_id(scope, &report.files[0]);
        let other = file_row_id(scope, &report.files[1]);
        assert_ne!(row, other);
        let mut changed = report.files[0].clone();
        changed.raw = "prefix/one".into();
        assert_ne!(row, file_row_id(scope, &changed), "identical presentation is not identical raw path");
        let mut changed = report.files[0].clone();
        changed.time += 1;
        assert_ne!(row, file_row_id(scope, &changed), "replaced version is not same control");
        let scroll = browser.scroll_identity().unwrap();

        // Exercise the production row scope and real button with the
        // renderer's nested layouts and reorder, without a click or cloud command.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme = ui::Theme::daylight();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(660.0, 400.0));
        let mut ids = [egui::Id::NULL; 2];
        for order in [[0, 1], [1, 0]] {
            let mut next = [egui::Id::NULL; 2];
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                for i in order {
                    with_file_row(ui, scope, &report.files[i], |ui| {
                        ui.horizontal(|ui| {
                            ui.label("synthetic");
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_enabled_ui(true, |ui| {
                                    let button = ui::widgets::icon_button_sized(ui, &theme, ui::icons::TRASH, "synthetic", false, 0, 22.0);
                                    assert!(!button.clicked());
                                    next[i] = button.id;
                                });
                            });
                        });
                    });
                }
            });
            textures.finish(&mut out);
            if order == [0, 1] { ids = next; } else { assert_eq!(ids, next); }
        }
        assert_ne!(ids[0], ids[1]);

        assert!(browser.choose(&report, Selection { names: vec![report.files[0].raw.clone()],
            label: "synthetic".into(), frame: 4 }, ids[0]));
        browser.cancel_selection(4);
        assert!(!browser.take_return_focus(ids[0], 4));
        browser.bind(1, 10, Path::new("/a"), 5, true);
        assert!(!browser.take_return_focus(ids[1], 5));
        assert!(browser.take_return_focus(ids[0], 5));
        assert!(!browser.take_return_focus(ids[0], 5));
        assert_eq!(browser.scroll_identity(), Some(scroll));
        assert!(browser.choose(&report, Selection { names: vec![report.files[0].raw.clone()],
            label: "synthetic".into(), frame: 5 }, ids[0]));
        browser.cancel_selection(5);
        browser.started(10, Instant::now()); // replacement readout retires the origin
        assert!(!browser.take_return_focus(ids[0], 6));
        assert!(browser.selection.is_none());

        let mut next = Browser::default();
        let now = Instant::now();
        next.bind(1, 10, Path::new("/a"), 6, true);
        next.request(now);
        next.start_with_stamp(stamp(2,1,false), now);
        next.finish_with_stamp(stamp(2,1,true), &report);
        assert_ne!(next.scroll_identity(), Some(scroll), "same AppID re-login has separate scroll/id");
        assert_ne!(next.list_identity(), Some(scope));
    }

    #[test]
    fn w52_refresh_returns_to_exact_visible_row_after_large_reorder() {
        use client::{Event, Link, State, state::Phase as SessionPhase};
        let mut state = State::default();
        state.phase = SessionPhase::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 1;
        state.account = "fixture".into();
        state.launch_epoch = 2;
        let now = Instant::now();
        let dir = Path::new("/synthetic");
        let mut browser = Browser::default();
        let mut report = sample();
        report.files = (0..800).map(|i| model::CloudFile {
            raw: format!("prefix//存档/{i}/данные.sav"),
            name: format!("prefix/存档/{i}/данные.sav"),
            size: i,
            ..Default::default()
        }).collect();
        report.cloud_files = report.files.len() as _;
        browser.bind_current(&state, 10, dir, 1, true);
        browser.request(now);
        state.apply(&Event::CloudSyncing { app_id: 10 });
        browser.started_scoped(&state, 10, now);
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        browser.finished_scoped(&state, &report);
        assert!(browser.listed_current(&state, &report));
        browser.set_open(true);
        browser.remember_visible_row(&report.files[643]);
        let origin = browser.list_identity().unwrap();
        browser.refresh(now);
        assert!(!browser.open && browser.selection.is_none() && browser.take_refresh_scroll().is_none());

        // Cached prior completion cannot reopen this view. The fresh check
        // moves the exact row, without carrying its old control identity.
        browser.finished_scoped(&state, &report);
        assert!(!browser.open && browser.readback().is_none());
        state.apply(&Event::CloudSyncing { app_id: 10 });
        browser.started_scoped(&state, 10, now);
        report.files.rotate_left(500);
        report.finished += 1;
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        browser.finished_scoped(&state, &report);
        browser.bind_current(&state, 10, dir, 2, true);
        assert!(browser.open && browser.listed_current(&state, &report));
        assert_ne!(browser.list_identity(), Some(origin));
        assert_eq!(browser.take_refresh_scroll(), Some(RefreshScroll::ReportRow(143)));
        assert_eq!(browser.take_refresh_scroll(), None);
        assert!(browser.selection.is_none() && browser.readback().is_none());
        assert!(browser.confirm(&report, 3).is_none());
    }

    #[test]
    fn w52_post_delete_check_reads_back_the_exact_reviewed_path_without_rearming() {
        use Readback::*;
        let now = Instant::now();
        for (change, expected, restore) in [
            (0, Present, Some(1)), // reordered, identical exact file and version
            (1, Missing, Some(0)), // exact row gone, survivor is a navigation anchor only
            (2, Unverified, Some(0)), // exact raw gone, same display name now on another key
            (3, Unverified, Some(0)), // original raw kept, metadata changed
            (4, Unverified, Some(1)), // check reports an unresolved conflict
        ] {
            let mut browser = selected();
            let report = sample();
            browser.remember_visible_row(&report.files[1]);
            assert_eq!(browser.confirm(&report, 5).unwrap(), ["prefix//one"]);
            assert!(browser.submitted && browser.readback().is_none());
            browser.refresh(now);
            let mut fresh = report.clone();
            fresh.finished += 1;
            fresh.files.swap(0, 1);
            match change {
                1 => { fresh.files.pop(); fresh.cloud_files -= 1; }
                2 => fresh.files[1].raw = fresh.files[1].name.clone(),
                3 => fresh.files[1].time += 1,
                4 => fresh.conflicts.push(Default::default()),
                _ => {}
            }
            browser.start_with_stamp(stamp(1, 2, false), now);
            browser.finish_with_stamp(stamp(1, 1, true), &report);
            assert!(browser.readback().is_none());
            browser.finish_with_stamp(stamp(1, 2, true), &fresh);
            assert!(browser.open && browser.listed(&fresh));
            assert_eq!(browser.readback(), Some(("prefix/one", expected)));
            assert_eq!(browser.take_refresh_scroll(), restore.map(RefreshScroll::ReportRow));
            assert!(browser.selection.is_none() && !browser.submitted);
            assert!(browser.confirm(&fresh, 5).is_none(), "readback is not a command ticket");
        }

        let mut browser = selected();
        let report = sample();
        browser.remember_visible_row(&report.files[0]);
        browser.refresh(now);
        browser.bind(1, 10, Path::new("/a"), 5, false);
        browser.start_with_stamp(stamp(1, 2, false), now);
        browser.finish_with_stamp(stamp(1, 2, true), &report);
        assert!(!browser.open && browser.take_refresh_scroll().is_none());
    }

    #[test]
    fn w52_date_order_retains_exact_paths_and_quota_metadata() {
        let make = |raw: &str, name: &str, time, size, size_reported| model::CloudFile {
            raw: raw.into(), name: name.into(), time, size, size_reported,
        };
        let mut report = sample();
        report.files = vec![
            make("dir/a.sav", "a.sav", 22, 0, false),
            make("dir/A.sav", "A.sav", 22, 0, true),
            make("old/item", "older", 10, 15, true),
            make("dir//new", "middle", 50, 4, true),
            make("dir/no-time", "before", 0, 17, true),
            make("dir/future", "future", 101, 21, true),
        ];
        report.cloud_files = 6;
        let copy = report.clone();
        assert_eq!(date_order(&report.files, 100), [3, 1, 0, 2, 4, 5]);
        assert_eq!(date_order(&report.files, 101), [5, 3, 1, 0, 2, 4]);
        assert!(same_report(&report, &copy), "view ordering did not change exact report fields");
        assert!(single_selectable(&report, "dir/A.sav"));
        assert!(single_selectable(&report, "dir/a.sav"));
        assert_eq!(report.files[1].reported_size(), Some(0));
        assert_eq!(report.files[0].reported_size(), None);
        assert!(date_order(&[], 100).is_empty());
    }

    #[test]
    fn w52_sorted_refresh_tracks_the_exact_report_row_then_resets_after_empty() {
        let now = Instant::now();
        let mut b = selected();
        b.selection = None;
        let mut report = sample();
        let mut fresh = report.clone();
        // Only the exact first file keeps its metadata; its report index and
        // visual position are distinct.
        fresh.files[1].time = 200;
        b.remember_visible_row(&report.files[0]);
        b.refresh(now);
        b.start_with_stamp(stamp(1, 2, false), now);
        fresh.finished += 1;
        b.finish_with_stamp(stamp(1, 2, true), &fresh);
        assert!(b.open && b.listed(&fresh));
        assert_eq!(date_order(&fresh.files, 200), [1, 0]);
        assert_eq!(b.take_refresh_scroll(), Some(RefreshScroll::ReportRow(0)));
        assert!(b.selection.is_none() && b.confirm(&fresh, 5).is_none());

        b.remember_visible_row(&fresh.files[0]);
        b.refresh(now);
        b.start_with_stamp(stamp(1, 3, false), now);
        fresh.files.clear();
        fresh.cloud_files = 0;
        fresh.finished += 1;
        b.finish_with_stamp(stamp(1, 3, true), &fresh);
        assert!(b.open && b.listed(&fresh));
        assert_eq!(b.take_refresh_scroll(), Some(RefreshScroll::Start));
        assert!(b.take_refresh_scroll().is_none());

        b.refresh(now);
        b.start_with_stamp(stamp(1, 4, false), now);
        report.finished = fresh.finished + 1;
        b.finish_with_stamp(stamp(1, 4, true), &report);
        assert_eq!(b.take_refresh_scroll(), Some(RefreshScroll::Start));
        assert!(b.selection.is_none() && b.confirm(&report, 5).is_none());
    }

    #[test]
    fn w53_cloud_refresh_keeps_same_key_after_metadata_change() {
        use client::{Event, Link, State, state::Phase as SessionPhase};
        let mut state = State::default();
        state.phase = SessionPhase::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 1;
        state.account = "fixture".into();
        state.launch_epoch = 2;
        let now = Instant::now();
        let dir = Path::new("/synthetic");
        let mut browser = Browser::default();
        let mut report = sample();
        report.files = (0..600).map(|i| model::CloudFile {
            raw: format!("prefix//存档/{i}/save.dat"),
            name: format!("prefix/存档/{i}/save.dat"),
            size: 100 + i,
            time: 1000 + i,
            size_reported: true,
        }).collect();
        report.cloud_files = report.files.len() as _;

        browser.bind_current(&state, 10, dir, 1, true);
        browser.request(now);
        state.apply(&Event::CloudSyncing { app_id: 10 });
        browser.started_scoped(&state, 10, now);
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        browser.finished_scoped(&state, &report);
        assert!(browser.listed_current(&state, &report));
        browser.set_open(true);
        browser.remember_visible_row(&report.files[427]);
        let old_scope = browser.list_identity().unwrap();
        let old_row_id = file_row_id(old_scope, &report.files[427]);
        let origin_btn = old_row_id.with("delete");
        assert!(browser.choose(&report, Selection {
            names: vec![report.files[427].raw.clone()],
            label: report.files[427].name.clone(),
            frame: 1,
        }, origin_btn));
        browser.cancel_selection(1);

        // Refresh after another device modifies size/time and reorders the long list.
        browser.refresh(now);
        assert!(!browser.open && browser.selection.is_none() && browser.take_refresh_scroll().is_none());
        state.apply(&Event::CloudSyncing { app_id: 10 });
        browser.started_scoped(&state, 10, now);
        report.files[427].size += 512;
        report.files[427].time += 3600;
        report.files.rotate_left(300);
        report.finished += 1;
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        browser.finished_scoped(&state, &report);
        browser.bind_current(&state, 10, dir, 2, true);
        assert!(browser.open && browser.listed_current(&state, &report));
        let new_scope = browser.list_identity().unwrap();
        assert_ne!(new_scope, old_scope);
        assert_ne!(file_row_id(new_scope, &report.files[127]), old_row_id);
        assert_eq!(browser.take_refresh_scroll(), Some(RefreshScroll::ReportRow(127)));
        assert_eq!(browser.take_refresh_scroll(), None);
        assert!(!browser.take_return_focus(origin_btn, 2));
        assert!(browser.selection.is_none() && !browser.submitted && browser.readback().is_none());
        assert!(browser.confirm(&report, 3).is_none());

        // Same display name on a different raw key must not hijack the anchor.
        browser.remember_visible_row(&report.files[127]);
        browser.refresh(now);
        state.apply(&Event::CloudSyncing { app_id: 10 });
        browser.started_scoped(&state, 10, now);
        report.files[127].raw = report.files[127].name.clone();
        report.finished += 1;
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        browser.finished_scoped(&state, &report);
        browser.bind_current(&state, 10, dir, 3, true);
        assert!(browser.open && browser.listed_current(&state, &report));
        assert_eq!(browser.take_refresh_scroll(), Some(RefreshScroll::Start));
        assert_eq!(browser.take_refresh_scroll(), None);

        // Duplicate or empty raw keys are rejected by the anchor helper.
        let mut dup_report = sample();
        dup_report.files[1].raw = dup_report.files[0].raw.clone();
        assert!(RefreshAnchor::from_file(&dup_report.files[0]).unwrap().unique_index(&dup_report).is_none());
        assert!(RefreshAnchor::from_file(&model::CloudFile::default()).is_none());

        // Readback still requires exact old metadata, while the navigation anchor
        // falls back to the unique matching raw row after metadata changes.
        let reviewed_raw = report.files[0].raw.clone();
        let reviewed_name = report.files[0].name.clone();
        browser.remember_visible_row(&report.files[10]);
        assert!(browser.choose(&report, Selection {
            names: vec![reviewed_raw],
            label: reviewed_name.clone(),
            frame: 3,
        }, egui::Id::new("reviewed-delete")));
        browser.bind_current(&state, 10, dir, 4, true);
        assert!(browser.confirm(&report, 4).is_some());
        browser.refresh(now);
        state.apply(&Event::CloudSyncing { app_id: 10 });
        browser.started_scoped(&state, 10, now);
        report.files[0].time += 99;
        report.files[10].size += 77;
        report.files.swap(0, 10);
        report.finished += 1;
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        browser.finished_scoped(&state, &report);
        browser.bind_current(&state, 10, dir, 5, true);
        assert!(browser.open && browser.listed_current(&state, &report));
        assert_eq!(browser.readback(), Some((reviewed_name.as_str(), Readback::Unverified)));
        assert_eq!(browser.take_refresh_scroll(), Some(RefreshScroll::ReportRow(0)));
        assert!(browser.selection.is_none() && !browser.submitted);
        assert!(browser.confirm(&report, 6).is_none());

        // Late old-account/epoch receipts and cross-account or copy switches drop the anchor.
        browser.remember_visible_row(&report.files[0]);
        browser.refresh(now);
        let stale_turn = state.cloud_readout_stamp(10).unwrap().turn + 1;
        let mut wrong_owner = stamp(2, stale_turn, false);
        wrong_owner.owner = 99;
        browser.start_with_stamp(wrong_owner, now);
        browser.finish_with_stamp(client::state::CloudReadoutStamp { finished: true, ..wrong_owner }, &report);
        assert!(!browser.open && browser.take_refresh_scroll().is_none());
        let old_account_stamp = stamp(2, stale_turn, true);
        state.steam_id = 2;
        state.launch_epoch = 3;
        browser.bind_current(&state, 10, dir, 6, true);
        browser.finish_with_stamp(old_account_stamp, &report);
        assert!(!browser.open && browser.take_refresh_scroll().is_none());
        assert!(!browser.listed_current(&state, &report));
    }

    #[test]
    fn w52_local_readout_wait_and_error_withhold_only_current_capacity() {
        let now = Instant::now();
        let dir = Path::new("/a");
        let mut b = selected();
        assert!(!b.blocks_capacity(1, 1, 10, dir, 4));
        b.refresh(now);
        for (o, e, a, d, f) in [
            (2, 1, 10, "/a", 4), (1, 2, 10, "/a", 4), (1, 1, 11, "/a", 4),
            (1, 1, 10, "/b", 4), (1, 1, 10, "/a", 3), (1, 1, 10, "/a", 6),
        ] {
            assert!(!b.blocks_capacity(o, e, a, Path::new(d), f));
        }
        assert!(b.blocks_capacity(1, 1, 10, dir, 5), "before CloudSyncing");
        assert!(b.waiting(now + Duration::from_secs(13)).is_none());
        assert!(b.failed() && b.blocks_capacity(1, 1, 10, dir, 5));
        b.request(now);
        b.start_with_stamp(stamp(1, 2, false), now);
        assert!(b.blocks_capacity(1, 1, 10, dir, 5), "during a current check");
        let fresh = sample();
        b.finish_with_stamp(stamp(1, 2, true), &fresh);
        assert!(b.listed(&fresh) && !b.blocks_capacity(1, 1, 10, dir, 5));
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
