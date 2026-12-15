//! Native Decky management. Only the confirmation page owns a Plan.
//! Plugin WebViews have no entry point into this state machine.

mod controls;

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

#[derive(Default)]
pub(super) struct Management {
    parent: Option<SectionState>,
    catalog: Option<Catalog>,
    selected: Option<Selection>,
    list: Option<SectionState>,
    review: Option<Review>,
    pending: Option<Pending>,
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
        if self.selected.is_some() && self.review.is_none() && self.list.is_none() {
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
        }
        // A page switch can occur between back() and the next sync_picker().
        self.catalog = None;
    }

    fn leave(&mut self) {
        self.review = None;
        self.selected = None;
        self.list = None;
        self.abort();
        self.returned = true;
    }

    fn abort(&mut self) {
        self.moved_row = None;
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

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, f: &mut Frame<'_>) -> Option<Navigation> {
        if !self.is_open() {
            return None;
        }
        let ctx = rows.ui.ctx().clone();
        let focused = rows.active
            && rows.ui.input(|i| {
                i.raw.focused
                    && i.viewport().focused != Some(false)
                    && i.viewport().minimized != Some(true)
                    && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
            });
        if !focused || !available() {
            self.blur();
            if !focused {
                rows.focus.current = Some(qa_id(BACK));
                let active = rows.active;
                rows.active = false;
                rows.button(qa_id(BACK), icons::BACK, t!("Back to plugins"), "", false);
                rows.active = active;
            } else {
                if rows.button(qa_id(BACK), icons::BACK, t!("Back to plugins"), "", false) {
                    return Some(Navigation::Back);
                }
                rows.note(t!("Plugin management is unavailable in this session."));
            }
            return None;
        }
        if self.collect() {
            self.suppress = true;
            return Some(Navigation::Focus(BACK));
        }
        if self.pending.is_none()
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
        if self.notice == Notice::Start && self.pending.is_none() {
            self.launch(f, ctx.clone(), None);
        }
        if let Some(review) = &mut self.review {
            let outcome = review.show(rows, self.catalog.as_ref(), self.selected.and_then(Selection::runtime));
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
        let blocked = std::mem::take(&mut self.suppress) || ctx.current_pass_index() != 0;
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
            controls::list(rows, self.notice, self.refresh_error, self.catalog.as_ref())
        };
        if blocked {
            return None;
        }
        match intent? {
            controls::Intent::Refresh => {
                self.launch(f, ctx, None);
                Some(Navigation::Focus(BACK))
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
