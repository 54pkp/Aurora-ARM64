//! Native Decky management. Only the confirmation page owns a Plan.
//! Plugin WebViews have no entry point into this state machine.

mod controls;
mod staging;

use super::grants;
use super::inventory::{Inventory, Status};
use super::loader::{
    Failure,
    manage::{self, Outcome, Plan},
};
use super::{DrawerRows, Frame, Navigation, SectionState, dedicated_session, qa_id};
use controls::{Choice, Selection};
use egui::Id;
use i18n::t;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use ui::icons;

const BACK: &str = "decky-manage-back";
const CANCEL: &str = "decky-manage-cancel";
const GRANTS_BTN: &str = "decky-manage-grants";
const REVIEW_LIMIT: Duration = Duration::from_secs(30);

struct Catalog {
    local: Inventory,
    state: manage::Snapshot,
}

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
enum Notice {
    #[default]
    Start,
    Ready,
    Expired,
    Verified,
    Queued,
    Unknown,
    Failed(Failure),
}

struct Review {
    plan: Plan,
    choice: Choice,
    confirm_id: Id,
    until: Instant,
    shown_at: Option<u64>,
}

enum Reply {
    Read(Catalog),
    Queued,
    Unknown,
}

struct Pending {
    task: JoinHandle<()>,
    rx: Receiver<Result<Reply, Failure>>,
    writing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GrantItem {
    name: String,
    version: String,
    method: String,
    root: bool,
    id: String,
}

impl From<grants::Entry> for GrantItem {
    fn from(entry: grants::Entry) -> Self {
        Self {
            name: entry.name,
            version: entry.version,
            method: entry.method,
            root: entry.root,
            id: entry.id,
        }
    }
}

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
enum GrantNotice {
    #[default]
    Start,
    Ready,
    Expired,
    Revoked,
    RevokedUnverified,
    RevokeFailed,
    ReadFailed,
    Unknown,
}

struct GrantReview {
    entry: GrantItem,
    confirm_id: Id,
    until: Instant,
    shown_at: Option<u64>,
}

enum GrantReply {
    Listed(Option<Vec<GrantItem>>),
    Revoked {
        outcome: grants::RevokeOutcome,
        entries: Option<Vec<GrantItem>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameAction {
    Proceed,
    Protected,
    Blur,
    Unavailable,
    FocusBack,
}

struct GrantPending {
    owner: u64,
    task: JoinHandle<()>,
    rx: Receiver<GrantReply>,
    writing: bool,
}

#[derive(Default)]
struct Grants {
    open: bool,
    owner: Option<u64>,
    entries: Option<Vec<GrantItem>>,
    saved_list: Option<SectionState>,
    review: Option<GrantReview>,
    pending: Option<GrantPending>,
    notice: GrantNotice,
    refresh_error: bool,
}

#[derive(Default)]
pub(super) struct Management {
    parent: Option<SectionState>,
    catalog: Option<Catalog>,
    selected: Option<Selection>,
    list: Option<SectionState>,
    review: Option<Review>,
    pending: Option<Pending>,
    grants: Grants,
    notice: Notice,
    refresh_error: Option<Failure>,
    moved_row: Option<Id>,
    suppress: bool,
    returned: bool,
}

// A timed-out blocking scan can outlive its caller. Keep the permit inside
// the worker so repeated Refresh presses cannot pile up more scans.
async fn scan_local() -> Result<Inventory, Failure> {
    static SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = SCAN.try_acquire().map_err(|_| Failure::Busy)?;
    let scan = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Inventory::scan()
    });
    tokio::time::timeout(Duration::from_secs(5), scan)
        .await
        .map_err(|_| Failure::Interrupted)?
        .map_err(|_| Failure::Interrupted)
}

fn available() -> bool {
    dedicated_session() && std::env::var("AURORA_ISOLATED_PROBE").as_deref() != Ok("1")
}

fn input_focused(i: &egui::InputState) -> bool {
    i.raw.focused
        && i.viewport().focused != Some(false)
        && i.viewport().minimized != Some(true)
        && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
}

fn window_focused(ui: &egui::Ui) -> bool {
    ui.input(input_focused)
}

fn owner_for(f: &Frame<'_>) -> Option<u64> {
    if f.app.demo || f.app.state.phase != client::state::Phase::LoggedIn || f.app.state.steam_id == 0 {
        return None;
    }
    Some(f.app.state.steam_id)
}

async fn run_grants<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    static IO: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = tokio::time::timeout(Duration::from_secs(5), IO.acquire())
        .await
        .ok()?
        .ok()?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    });
    tokio::time::timeout(Duration::from_secs(5), task).await.ok()?.ok()
}

fn normalize_entries(entries: Vec<grants::Entry>) -> Vec<GrantItem> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.id.trim().is_empty() || out.iter().any(|existing: &GrantItem| existing.id == entry.id) {
            continue;
        }
        out.push(GrantItem::from(entry));
    }
    out
}

impl Grants {
    fn sync_owner(&mut self, owner: Option<u64>) -> bool {
        if self.owner == owner {
            return false;
        }
        self.owner = owner;
        if let Some(pending) = self.pending.take() {
            pending.task.abort();
        }
        self.entries = None;
        self.review = None;
        self.saved_list = None;
        self.refresh_error = false;
        self.notice = GrantNotice::Start;
        true
    }

    fn enter(&mut self, owner: Option<u64>) {
        self.sync_owner(owner);
        self.open = true;
        self.entries = None;
        self.review = None;
        self.saved_list = None;
        self.refresh_error = false;
        if self.notice != GrantNotice::Unknown {
            self.notice = GrantNotice::Start;
        }
    }

    fn blur(&mut self) {
        self.review = None;
        if self.pending.as_ref().is_some_and(|p| !p.writing) && self.notice != GrantNotice::Unknown {
            self.notice = GrantNotice::Expired;
        }
        self.abort();
        self.entries = None;
        self.saved_list = None;
        if matches!(self.notice, GrantNotice::Ready | GrantNotice::Revoked) {
            self.notice = GrantNotice::Expired;
        }
    }

    fn close(&mut self) {
        self.open = false;
        self.review = None;
        self.saved_list = None;
        self.entries = None;
        self.refresh_error = false;
        self.abort();
    }

    fn abort(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.task.abort();
            if pending.writing {
                self.entries = None;
                self.notice = GrantNotice::Unknown;
            }
        }
    }

    fn launch_list(&mut self, f: &Frame<'_>, ctx: egui::Context, owner: u64) {
        if self.pending.is_some() || !self.open || !available() {
            return;
        }
        self.review = None;
        self.entries = None;
        self.saved_list = None;
        self.refresh_error = false;
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let entries = if available() {
                run_grants(move || {
                    if let Some(lifecycle) = staging::PluginLifecycle::default_local() {
                        let _ = lifecycle.reconcile_pending_grants(owner, &staging::LiveGrantStore);
                    }
                    grants::list(owner).map(normalize_entries)
                })
                .await
                .flatten()
            } else {
                None
            };
            if tx.send(GrantReply::Listed(entries)).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some(GrantPending {
            owner,
            task,
            rx,
            writing: false,
        });
    }

    fn launch_revoke(&mut self, f: &Frame<'_>, ctx: egui::Context, owner: u64, id: String) {
        if self.pending.is_some() || !self.open || !available() {
            return;
        }
        self.review = None;
        self.entries = None;
        self.saved_list = None;
        self.refresh_error = false;
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            if !available() {
                if tx
                    .send(GrantReply::Revoked {
                        outcome: grants::RevokeOutcome::Failed,
                        entries: None,
                    })
                    .is_ok()
                {
                    ctx.request_repaint();
                }
                return;
            }
            let reply = run_grants(move || {
                let outcome = grants::revoke_outcome(owner, &id);
                let entries = grants::list(owner).map(normalize_entries);
                GrantReply::Revoked { outcome, entries }
            })
            .await;
            if let Some(reply) = reply {
                if tx.send(reply).is_ok() {
                    ctx.request_repaint();
                }
            } else {
                drop(tx);
                ctx.request_repaint();
            }
        });
        self.pending = Some(GrantPending {
            owner,
            task,
            rx,
            writing: true,
        });
    }

    fn collect(&mut self, current_owner: Option<u64>) -> bool {
        let Some(pending) = &self.pending else { return false };
        let reply = match pending.rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) if pending.writing => {
                let owner = pending.owner;
                self.pending = None;
                if current_owner == Some(owner) {
                    self.entries = None;
                    self.notice = GrantNotice::Unknown;
                    return true;
                }
                return false;
            }
            Err(TryRecvError::Disconnected) => {
                let owner = pending.owner;
                self.pending = None;
                if current_owner == Some(owner) {
                    self.entries = None;
                    if self.notice == GrantNotice::Unknown {
                        self.refresh_error = true;
                    } else {
                        self.notice = GrantNotice::ReadFailed;
                    }
                    return true;
                }
                return false;
            }
            Ok(reply) => reply,
        };
        let owner = pending.owner;
        let writing = pending.writing;
        self.pending = None;
        if current_owner != Some(owner) {
            return false;
        }
        match reply {
            GrantReply::Listed(Some(entries)) => {
                self.entries = Some(entries);
                self.refresh_error = false;
                self.notice = GrantNotice::Ready;
            }
            GrantReply::Listed(None) => {
                self.entries = None;
                if !writing && self.notice == GrantNotice::Unknown {
                    self.refresh_error = true;
                } else {
                    self.notice = GrantNotice::ReadFailed;
                }
            }
            GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed | grants::RevokeOutcome::NotFound,
                entries: Some(entries),
            } => {
                self.entries = Some(entries);
                self.refresh_error = false;
                self.notice = GrantNotice::Revoked;
            }
            GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed | grants::RevokeOutcome::NotFound,
                entries: None,
            } => {
                self.entries = None;
                self.refresh_error = false;
                self.notice = GrantNotice::RevokedUnverified;
            }
            GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Failed,
                entries,
            } => {
                self.entries = entries;
                self.refresh_error = false;
                self.notice = GrantNotice::RevokeFailed;
            }
        }
        true
    }
}

/// Apply Loader preferences to the picker only. The management catalog must
/// retain hidden entries so they can always be restored.
pub(super) fn apply_to_picker(local: &mut Inventory, state: &manage::Snapshot) {
    let entries = state.plugins();
    local.version = Some(state.loader_version().to_owned());
    local.plugins.retain_mut(|plugin| {
        let entry = entries.iter().find(|p| p.name == plugin.name);
        plugin.loaded_version = entry.and_then(|p| p.version.clone());
        plugin.status = match entry {
            None => Status::Missing,
            Some(p) if p.disabled => Status::Disabled,
            Some(_) => Status::Loaded,
        };
        !entry.is_some_and(|p| p.hidden)
    });
    local
        .plugins
        .sort_by_cached_key(|p| entries.iter().position(|e| e.name == p.name).unwrap_or(usize::MAX));
}

impl Management {
    pub(super) fn is_open(&self) -> bool {
        self.parent.is_some()
    }

    pub(super) fn open(&mut self, section: &mut SectionState) {
        if self.is_open() {
            return;
        }
        self.parent = Some(std::mem::take(section));
        section.focus.current = Some(qa_id(BACK));
        self.returned = false;
        self.catalog = None;
        self.suppress = true;
        if !matches!(self.notice, Notice::Unknown | Notice::Queued) {
            self.notice = Notice::Start;
        }
    }

    // Called by Panel::navigate before it resets the drawer for a detail.
    pub(super) fn remember_list(&mut self, section: &mut SectionState) {
        if self.grants.open && self.grants.review.is_some() && self.grants.saved_list.is_none() {
            self.grants.saved_list = Some(std::mem::take(section));
        } else if (self.selected.is_some() || self.grants.open)
            && self.review.is_none()
            && self.grants.review.is_none()
            && self.list.is_none()
        {
            self.list = Some(std::mem::take(section));
        }
    }

    pub(super) fn back(&mut self, section: &mut SectionState) -> bool {
        if !self.is_open() {
            return false;
        }
        self.suppress = true;
        if self.review.take().is_some() {
            *section = SectionState::default();
            section.focus.current = Some(qa_id(BACK));
        } else if let Some(review) = self.grants.review.take() {
            *section = self.grants.saved_list.take().unwrap_or_default();
            section.focus.current = self
                .grants
                .entries
                .as_ref()
                .and_then(|list| list.iter().find(|entry| entry.id == review.entry.id))
                .map(|entry| controls::grant_id(&entry.id))
                .or(Some(qa_id(BACK)));
        } else if self.grants.open {
            self.grants.close();
            *section = self.list.take().unwrap_or_default();
            section.focus.current = Some(qa_id(GRANTS_BTN));
        } else if let Some(selected) = self.selected.take() {
            *section = self.list.take().unwrap_or_default();
            section.focus.current = self.catalog.as_ref().and_then(|c| selected.id(c));
        } else {
            *section = self.parent.take().unwrap_or_default();
            self.leave();
        }
        true
    }

    pub(super) fn blur(&mut self) {
        self.review = None;
        self.grants.blur();
        self.suppress = true;
        if self.pending.as_ref().is_some_and(|p| !p.writing) && !matches!(self.notice, Notice::Unknown | Notice::Queued) {
            self.notice = Notice::Expired;
        }
        self.abort();
        self.catalog = None;
        self.selected = None;
        self.list = None;
        if matches!(self.notice, Notice::Ready | Notice::Verified) {
            self.notice = Notice::Expired;
        }
    }

    pub(super) fn close(&mut self) {
        if self.parent.take().is_some() {
            self.leave();
        } else {
            self.grants.close();
        }
        // A page switch can occur between back() and the next sync_picker().
        self.catalog = None;
    }

    fn leave(&mut self) {
        self.review = None;
        self.selected = None;
        self.list = None;
        self.grants.close();
        self.abort();
        self.returned = true;
    }

    fn abort(&mut self) {
        self.moved_row = None;
        self.grants.abort();
        if let Some(pending) = self.pending.take() {
            pending.task.abort();
            if pending.writing {
                self.catalog = None;
                self.notice = Notice::Unknown;
            }
        }
    }

    /// Called by the picker before processing input. On true still draw the
    /// list to preserve focus and scroll, but ignore activations. The layer
    /// may deliver B and A as separate batches in one frame.
    pub(super) fn sync_picker(&mut self, picker: &mut Option<super::Snapshot>) -> bool {
        if !std::mem::take(&mut self.returned) {
            return false;
        }
        if let Some(Catalog { mut local, state }) = self.catalog.take() {
            apply_to_picker(&mut local, &state);
            *picker = Some(super::Snapshot { local, runtime: Ok(()) });
        } else if let Some(picker) = picker {
            picker.runtime = Err(match self.notice {
                Notice::Failed(reason) => reason,
                _ => Failure::Interrupted,
            });
            picker.local = Inventory {
                unavailable: true,
                ..Default::default()
            };
        }
        true
    }

    fn launch(&mut self, f: &Frame<'_>, ctx: egui::Context, plan: Option<Plan>) {
        if self.pending.is_some() || !self.is_open() || !available() {
            return;
        }
        self.review = None;
        self.selected = None;
        let writing = plan.is_some();
        self.refresh_error = None;
        // A second A press from the confirmation frame must not activate
        // the newly focused Back button and abort the in-flight change.
        self.suppress = true;
        // An aborted read or a write must not republish old local metadata.
        self.catalog = None;
        self.list = None;
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let result = async {
                if !available() {
                    return Err(Failure::Session);
                }
                if let Some(plan) = plan {
                    let state = match plan.apply_confirmed().await? {
                        Outcome::Verified(state) => state,
                        Outcome::Unknown => return Ok(Reply::Unknown),
                        Outcome::Queued => return Ok(Reply::Queued),
                    };
                    // Reuse the existing Loader readback. Refresh local metadata only.
                    let local = scan_local().await.unwrap_or_else(|_| Inventory {
                        unavailable: true,
                        ..Default::default()
                    });
                    return Ok(Reply::Read(Catalog { local, state }));
                }
                let local = scan_local().await?;
                let state = manage::inspect().await?;
                Ok(Reply::Read(Catalog { local, state }))
            }
            .await;
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some(Pending { task, rx, writing });
    }

    fn collect(&mut self) -> bool {
        let Some(pending) = &self.pending else { return false };
        let result = match pending.rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) if pending.writing => Ok(Reply::Unknown),
            Err(TryRecvError::Disconnected) => Err(Failure::Interrupted),
            Ok(result) => result,
        };
        let writing = pending.writing;
        self.pending = None;
        self.notice = match result {
            Ok(Reply::Read(catalog)) => {
                self.catalog = Some(catalog);
                if writing { Notice::Verified } else { Notice::Ready }
            }
            Ok(Reply::Unknown) => Notice::Unknown,
            Ok(Reply::Queued) => Notice::Queued,
            // A failed manual refresh tells us nothing about a previous write.
            Err(error) if !writing && matches!(self.notice, Notice::Unknown | Notice::Queued) => {
                self.refresh_error = Some(error);
                self.notice
            }
            Err(error) => Notice::Failed(error),
        };
        if !matches!(self.notice, Notice::Ready | Notice::Verified) {
            self.catalog = None;
        }
        true
    }

    fn prepare_frame(
        &mut self,
        owner: Option<u64>,
        focused: bool,
        active: bool,
        is_available: bool,
    ) -> FrameAction {
        if self.grants.sync_owner(owner) && self.grants.open {
            self.suppress = true;
            if owner.is_none() {
                self.grants.open = false;
                self.list = None;
            }
            return FrameAction::FocusBack;
        }
        if !focused {
            self.blur();
            return FrameAction::Blur;
        }
        if !is_available {
            self.blur();
            return FrameAction::Unavailable;
        }
        if !active {
            // Protected inactive frame after inner Back (protect_decky): ignore input
            // without blurring or discarding restored focus and cached state.
            return FrameAction::Protected;
        }
        FrameAction::Proceed
    }

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, f: &mut Frame<'_>) -> Option<Navigation> {
        if !self.is_open() {
            return None;
        }
        let ctx = rows.ui.ctx().clone();
        let owner = owner_for(f);
        let frame = self.prepare_frame(owner, window_focused(rows.ui), rows.active, available());
        // A protected frame follows an inner Back (Quick Access sets
        // protect_decky so a same-batch A cannot activate a row). Keep drawing
        // the restored page with `rows.active == false` so the focus engine
        // still sees the restored item; otherwise it would reset focus before
        // the next active frame. No input, navigation or task launch is allowed.
        let protected = matches!(frame, FrameAction::Protected);
        match frame {
            FrameAction::FocusBack => return Some(Navigation::Focus(BACK)),
            FrameAction::Blur => {
                rows.focus.current = Some(qa_id(BACK));
                let active = rows.active;
                rows.active = false;
                rows.button(qa_id(BACK), icons::BACK, t!("Back to plugins"), "", false);
                rows.active = active;
                return None;
            }
            FrameAction::Unavailable => {
                if rows.button(qa_id(BACK), icons::BACK, t!("Back to plugins"), "", false) {
                    return Some(Navigation::Back);
                }
                rows.note(t!("Plugin management is unavailable in this session."));
                return None;
            }
            FrameAction::Protected | FrameAction::Proceed => {}
        }
        let loader_done = self.collect();
        let grants_done = self.grants.collect(owner);
        if (loader_done || grants_done) && !protected {
            self.suppress = true;
            return Some(Navigation::Focus(BACK));
        }
        if self.grants.open {
            if !protected
                && self.grants.notice == GrantNotice::Start
                && self.grants.pending.is_none()
                && let Some(owner) = owner
            {
                self.grants.launch_list(f, ctx.clone(), owner);
            }
            if let Some(review) = &mut self.grants.review {
                let outcome = review.show(rows, self.catalog.as_ref());
                if protected {
                    return None;
                }
                return match outcome {
                    controls::Decision::Wait => None,
                    controls::Decision::Cancel => Some(Navigation::Back),
                    controls::Decision::Confirm => {
                        let review = self.grants.review.take()?;
                        self.grants.saved_list = None;
                        self.suppress = true;
                        if let Some(owner) = owner {
                            self.grants.launch_revoke(f, ctx, owner, review.entry.id);
                        } else {
                            self.grants.open = false;
                            self.list = None;
                        }
                        Some(Navigation::Focus(BACK))
                    }
                };
            }
            let blocked = protected || std::mem::take(&mut self.suppress) || ctx.current_pass_index() != 0;
            if rows.button(qa_id(BACK), icons::BACK, t!("Manage plugins"), "", false) && !blocked {
                return Some(Navigation::Back);
            }
            if let Some(job) = &self.grants.pending {
                rows.note(if job.writing {
                    t!("Revoking saved permission…")
                } else {
                    t!("Checking saved permissions…")
                });
                return None;
            }
            let intent = controls::grants_list(
                rows,
                self.grants.notice,
                self.grants.refresh_error,
                self.grants.entries.as_deref(),
            );
            if blocked {
                return None;
            }
            return match intent? {
                controls::GrantIntent::Refresh => {
                    if let Some(owner) = owner {
                        self.grants.launch_list(f, ctx, owner);
                    }
                    self.suppress = true;
                    Some(Navigation::Focus(BACK))
                }
                controls::GrantIntent::Review(index) => {
                    let entry = self.grants.entries.as_ref()?.get(index)?.clone();
                    self.grants.review = Some(GrantReview {
                        entry,
                        confirm_id: qa_id("decky-manage-grant-confirm").with(ctx.cumulative_frame_nr()),
                        until: Instant::now() + REVIEW_LIMIT,
                        shown_at: None,
                    });
                    Some(Navigation::Focus(CANCEL))
                }
            };
        }
        if !protected
            && self.pending.is_none()
            && let Some(id) = self.moved_row.take()
            && self.notice == Notice::Verified
            && self
                .catalog
                .as_ref()
                .is_some_and(|c| c.state.plugins().iter().any(|p| controls::selected_id(p) == id))
        {
            // Resolve the moved row against the new snapshot, never the old index.
            rows.focus.current = Some(id);
        }
        if !protected && self.notice == Notice::Start && self.pending.is_none() {
            self.launch(f, ctx.clone(), None);
        }
        if let Some(review) = &mut self.review {
            let outcome = review.show(rows, self.catalog.as_ref(), self.selected.and_then(Selection::runtime));
            if protected {
                return None;
            }
            return match outcome {
                controls::Decision::Wait => None,
                controls::Decision::Cancel => {
                    self.review = None;
                    self.suppress = true;
                    Some(Navigation::Focus(BACK))
                }
                controls::Decision::Confirm => {
                    let review = self.review.take()?;
                    if matches!(
                        review.choice,
                        Choice::Plugin(manage::Action::MoveUp | manage::Action::MoveDown)
                    ) {
                        self.moved_row = self.selected?.id(self.catalog.as_ref()?);
                    }
                    self.launch(f, ctx, Some(review.plan));
                    Some(Navigation::Focus(BACK))
                }
            };
        }
        let blocked = protected || std::mem::take(&mut self.suppress) || ctx.current_pass_index() != 0;
        if rows.button(
            qa_id(BACK),
            icons::BACK,
            if self.selected.is_some() {
                t!("Manage plugins")
            } else {
                t!("Back to plugins")
            },
            "",
            false,
        ) && !blocked
        {
            return Some(Navigation::Back);
        }
        if let Some(job) = &self.pending {
            rows.note(if job.writing {
                t!("Applying the confirmed change…")
            } else {
                t!("Checking installed plugins and Decky Loader…")
            });
            return None;
        }
        let intent = if let (Some(catalog), Some(index)) = (&self.catalog, self.selected) {
            catalog.details(rows, index)
        } else {
            controls::list(rows, self.notice, self.refresh_error, self.catalog.as_ref(), owner.is_some())
        };
        if blocked {
            return None;
        }
        match intent? {
            controls::Intent::Refresh => {
                self.launch(f, ctx, None);
                Some(Navigation::Focus(BACK))
            }
            controls::Intent::Grants => {
                if owner.is_some() {
                    self.grants.enter(owner);
                    self.suppress = true;
                    return Some(Navigation::Focus(BACK));
                }
                None
            }
            controls::Intent::Select(index) => {
                self.selected = Some(index);
                self.suppress = true;
                Some(Navigation::Focus(BACK))
            }
            controls::Intent::Review(choice) => {
                let catalog = self.catalog.as_ref()?;
                match catalog.prepare(choice, self.selected.and_then(Selection::runtime)) {
                    Ok(plan) => {
                        self.review = Some(Review {
                            plan,
                            choice,
                            confirm_id: qa_id("decky-manage-confirm").with(ctx.cumulative_frame_nr()),
                            until: Instant::now() + REVIEW_LIMIT,
                            shown_at: None,
                        });
                        Some(Navigation::Focus(CANCEL))
                    }
                    Err(error) => {
                        self.notice = Notice::Failed(error);
                        self.catalog = None;
                        self.selected = None;
                        self.list = None;
                        Some(Navigation::Focus(BACK))
                    }
                }
            }
        }
    }
}

impl Drop for Management {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod grants_tests {
    use super::*;

    fn sample_item(id: &str, root: bool) -> GrantItem {
        GrantItem::from(grants::Entry {
            name: "Uninstalled Plugin".into(),
            version: "1.2.3".into(),
            method: "apply_profile".into(),
            root,
            id: id.into(),
        })
    }

    fn grant_job(owner: u64, writing: bool) -> (GrantPending, mpsc::Sender<GrantReply>) {
        let (tx, rx) = mpsc::channel();
        let task = tokio::spawn(std::future::pending::<()>());
        (GrantPending { owner, task, rx, writing }, tx)
    }

    #[test]
    fn short_hash_distinguishes_variants_and_hides_raw_ids() {
        let a = controls::short_hash("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
        let b = controls::short_hash("fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210");
        assert_eq!(a, "01234567");
        assert_eq!(b, "fedcba98");
        let c = controls::short_hash("same-prefix:secret-arg-one");
        let d = controls::short_hash("same-prefix:secret-arg-two");
        assert_eq!(c.len(), 8);
        assert_eq!(d.len(), 8);
        assert_ne!(c, d);
        assert!(!c.contains("secret") && c.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!d.contains("secret") && d.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn grants_navigation_restores_manage_and_grant_focus() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        let parent = qa_id("decky-manage");
        section.focus.current = Some(parent);
        page.open(&mut section);

        section.focus.current = Some(qa_id(GRANTS_BTN));
        section.scroll.pos = 42.0;
        page.grants.enter(Some(7));
        page.remember_list(&mut section);
        section = SectionState::default();
        section.focus.current = Some(qa_id(BACK));

        let item = sample_item("0123456789abcdef", true);
        let item_focus = controls::grant_id(&item.id);
        page.grants.entries = Some(vec![item.clone()]);
        section.focus.current = Some(item_focus);
        section.scroll.pos = 88.0;

        page.grants.review = Some(GrantReview {
            entry: item,
            confirm_id: qa_id("decky-manage-grant-confirm").with(1u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        page.remember_list(&mut section);
        section = SectionState::default();
        section.focus.current = Some(qa_id(CANCEL));

        assert!(page.back(&mut section));
        assert!(page.grants.open && page.grants.review.is_none());
        assert_eq!(section.focus.current, Some(item_focus));
        assert_eq!(section.scroll.pos, 88.0);

        assert!(page.back(&mut section));
        assert!(!page.grants.open);
        assert_eq!(section.focus.current, Some(qa_id(GRANTS_BTN)));
        assert_eq!(section.scroll.pos, 42.0);

        assert!(page.back(&mut section));
        assert!(!page.is_open());
        assert_eq!(section.focus.current, Some(parent));
    }

    #[tokio::test]
    async fn grants_blur_and_account_change_discard_stale_state() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.grants.enter(Some(101));
        page.grants.entries = Some(vec![sample_item("aaaa1111bbbb2222", false)]);
        page.grants.review = Some(GrantReview {
            entry: sample_item("aaaa1111bbbb2222", false),
            confirm_id: qa_id("decky-manage-grant-confirm").with(2u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        let (job, tx) = grant_job(101, true);
        page.grants.pending = Some(job);

        page.blur();
        assert!(page.grants.review.is_none());
        assert!(page.grants.entries.is_none());
        assert!(page.grants.pending.is_none());
        assert_eq!(page.grants.notice, GrantNotice::Unknown);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![]),
            })
            .is_err()
        );

        // Switching account resets notice/entries and ignores stale replies from the old owner.
        let (stale, tx) = grant_job(101, false);
        page.grants.pending = Some(stale);
        assert!(page.grants.sync_owner(Some(202)));
        assert_eq!(page.grants.notice, GrantNotice::Start);
        assert!(tx.send(GrantReply::Listed(Some(vec![]))).is_err());
        assert!(page.grants.sync_owner(None));
        assert_eq!(page.grants.owner, None);
    }

    #[tokio::test]
    async fn grants_collect_tracks_revoke_results_and_preserves_unknown_on_failed_refresh() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.grants.enter(Some(55));

        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::Revoked);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(0));

        // An already-absent grant (NotFound) still ran a clean barrier and must
        // refresh cleanly without showing a false failure banner.
        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::NotFound,
                entries: Some(vec![sample_item("aaaa1111bbbb2222", false)]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::Revoked);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(1));

        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::NotFound,
                entries: None,
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::RevokedUnverified);
        assert!(page.grants.entries.is_none());

        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Failed,
                entries: Some(vec![sample_item("1111222233334444", false)]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::RevokeFailed);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(1));

        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        drop(tx);
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::Unknown);
        assert!(page.grants.entries.is_none());

        let (job, tx) = grant_job(55, false);
        page.grants.pending = Some(job);
        assert!(tx.send(GrantReply::Listed(None)).is_ok());
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::Unknown);
        assert!(page.grants.refresh_error);
    }

    #[test]
    fn local_bridge_read_grant_renders_friendly_label() {
        let friendly = t!("Local read-only connection");
        let id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

        assert_eq!(controls::grant_method_label("local_bridge_read"), friendly);
        assert!(!controls::grant_method_label("local_bridge_read").contains("local_bridge_read"));
        assert_eq!(
            controls::grant_scope_detail("local_bridge_read", id),
            format!("{friendly} · #01234567")
        );

        assert_eq!(controls::grant_method_label("apply_profile"), "apply_profile");
        assert_eq!(
            controls::grant_scope_detail("apply_profile", id),
            t!("Method {method} · #{hash}", method = "apply_profile", hash = "01234567")
        );
        assert_eq!(controls::grant_method_label("bad\u{202e}x"), t!("Unknown"));
    }

    #[tokio::test]
    async fn back_protected_inactive_frame_preserves_state_and_focus_while_blur_and_owner_cancel() {
        let mut input = egui::InputState::default();
        input.raw.focused = true;
        assert!(input_focused(&input));
        input.events.push(egui::Event::WindowFocused(false));
        assert!(!input_focused(&input));
        input.events.clear();
        input.raw.focused = false;
        assert!(!input_focused(&input));

        let mut page = Management::default();
        let mut section = SectionState::default();
        let parent = qa_id("decky-manage");
        section.focus.current = Some(parent);
        page.open(&mut section);
        page.notice = Notice::Ready;

        // Enter Saved permissions from Manage plugins and open a revoke confirmation.
        section.focus.current = Some(qa_id(GRANTS_BTN));
        section.scroll.pos = 36.0;
        page.grants.enter(Some(7));
        page.remember_list(&mut section);
        section = SectionState::default();
        section.focus.current = Some(qa_id(BACK));

        let item = sample_item("0123456789abcdef", true);
        let item_focus = controls::grant_id(&item.id);
        page.grants.entries = Some(vec![item.clone()]);
        page.grants.notice = GrantNotice::Ready;
        section.focus.current = Some(item_focus);
        section.scroll.pos = 72.0;

        page.grants.review = Some(GrantReview {
            entry: item.clone(),
            confirm_id: qa_id("decky-manage-grant-confirm").with(1u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        page.remember_list(&mut section);
        section = SectionState::default();
        section.focus.current = Some(qa_id(CANCEL));

        // B -> protected inactive frame (same-batch B+A) -> next active frame.
        assert!(page.back(&mut section));
        assert!(page.grants.open && page.grants.review.is_none());
        assert_eq!(section.focus.current, Some(item_focus));
        assert_eq!(section.scroll.pos, 72.0);
        assert!(page.suppress);

        // Protected inactive frame while raw window focused: early return, no input, state & focus preserved.
        assert_eq!(page.prepare_frame(Some(7), true, false, true), FrameAction::Protected);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(1));
        assert_eq!(page.grants.notice, GrantNotice::Ready);
        assert!(page.list.is_some());
        assert_eq!(section.focus.current, Some(item_focus));
        assert_eq!(section.scroll.pos, 72.0);
        // Same-batch A cannot slip through: suppress stays armed until the first active frame paints.
        assert!(page.suppress);

        // Next active frame proceeds with restored focus and cached entries intact.
        assert_eq!(page.prepare_frame(Some(7), true, true, true), FrameAction::Proceed);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(1));
        assert_eq!(section.focus.current, Some(item_focus));
        assert!(std::mem::take(&mut page.suppress));
        assert!(!page.suppress);

        // B out of Saved permissions -> protected inactive frame -> active frame keeps Manage focus.
        assert!(page.back(&mut section));
        assert!(!page.grants.open);
        assert_eq!(section.focus.current, Some(qa_id(GRANTS_BTN)));
        assert_eq!(section.scroll.pos, 36.0);
        assert_eq!(page.prepare_frame(Some(7), true, false, true), FrameAction::Protected);
        assert_eq!(page.notice, Notice::Ready);
        assert_eq!(section.focus.current, Some(qa_id(GRANTS_BTN)));
        assert_eq!(page.prepare_frame(Some(7), true, true, true), FrameAction::Proceed);
        assert_eq!(page.notice, Notice::Ready);

        // True window blur still cancels review, aborts pending task, and clears cached state.
        page.grants.enter(Some(7));
        page.grants.entries = Some(vec![item.clone()]);
        page.grants.notice = GrantNotice::Ready;
        page.grants.review = Some(GrantReview {
            entry: item.clone(),
            confirm_id: qa_id("decky-manage-grant-confirm").with(2u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        let (job, tx) = grant_job(7, false);
        page.grants.pending = Some(job);
        assert_eq!(page.prepare_frame(Some(7), false, false, true), FrameAction::Blur);
        assert!(page.grants.review.is_none());
        assert!(page.grants.entries.is_none());
        assert!(page.grants.pending.is_none());
        assert_eq!(page.grants.notice, GrantNotice::Expired);
        assert!(tx.send(GrantReply::Listed(Some(vec![]))).is_err());

        // Owner change cancels immediately even on an inactive frame, and logout closes Saved permissions.
        page.grants.entries = Some(vec![item.clone()]);
        page.grants.review = Some(GrantReview {
            entry: item,
            confirm_id: qa_id("decky-manage-grant-confirm").with(3u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        let (job, tx) = grant_job(7, true);
        page.grants.pending = Some(job);
        assert_eq!(page.prepare_frame(Some(8), true, false, true), FrameAction::FocusBack);
        assert!(page.grants.open);
        assert_eq!(page.grants.owner, Some(8));
        assert!(page.grants.entries.is_none() && page.grants.review.is_none() && page.grants.pending.is_none());
        assert_eq!(page.grants.notice, GrantNotice::Start);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![]),
            })
            .is_err()
        );

        assert_eq!(page.prepare_frame(None, true, false, true), FrameAction::FocusBack);
        assert!(!page.grants.open);
        assert_eq!(page.grants.owner, None);
    }
}
