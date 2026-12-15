//! Native Decky management. Only the confirmation page owns a Plan.
//! Plugin WebViews have no entry point into this state machine.

mod controls;

use super::inventory::{Inventory, Status};
use super::loader::{
    Failure,
    manage::{self, Outcome, Plan},
};
use super::{DrawerRows, Frame, Navigation, SectionState, dedicated_session, qa_id};
use controls::{Choice, selected_id};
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
    Write(Outcome),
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
    selected: Option<usize>,
    review: Option<Review>,
    pending: Option<Pending>,
    notice: Notice,
    suppress: bool,
    returned: bool,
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

    pub(super) fn back(&mut self, section: &mut SectionState) -> bool {
        if !self.is_open() {
            return false;
        }
        self.suppress = true;
        if self.review.take().is_some() {
            *section = SectionState::default();
            section.focus.current = Some(qa_id(BACK));
        } else if let Some(index) = self.selected.take() {
            *section = SectionState::default();
            section.focus.current = self
                .catalog
                .as_ref()
                .and_then(|c| c.state.plugins().get(index))
                .map(selected_id);
        } else {
            *section = self.parent.take().unwrap_or_default();
            self.leave();
        }
        true
    }

    pub(super) fn blur(&mut self) {
        self.review = None;
        self.suppress = true;
        if self.pending.as_ref().is_some_and(|p| p.writing) {
            self.abort();
        }
    }

    pub(super) fn close(&mut self) {
        if self.parent.take().is_some() {
            self.leave();
        }
    }

    fn leave(&mut self) {
        self.review = None;
        self.selected = None;
        self.abort();
        self.returned = true;
    }

    fn abort(&mut self) {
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
            for p in &mut picker.local.plugins {
                p.status = Status::Unknown;
                p.loaded_version = None;
            }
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
        // A second A press from the confirmation frame must not activate
        // the newly focused Back button and abort the in-flight change.
        self.suppress = true;
        if !writing {
            // Cancelling a refresh must not return the previous snapshot as current.
            self.catalog = None;
        }
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let result = async {
                if !available() {
                    return Err(Failure::Session);
                }
                if let Some(plan) = plan {
                    return plan.apply_confirmed().await.map(Reply::Write);
                }
                let local = tokio::task::spawn_blocking(Inventory::scan)
                    .await
                    .map_err(|_| Failure::Session)?;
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
            Err(TryRecvError::Disconnected) if pending.writing => Ok(Reply::Write(Outcome::Unknown)),
            Err(TryRecvError::Disconnected) => Err(Failure::Interrupted),
            Ok(result) => result,
        };
        self.pending = None;
        self.notice = match result {
            Ok(Reply::Read(catalog)) => {
                self.catalog = Some(catalog);
                Notice::Ready
            }
            Ok(Reply::Write(Outcome::Verified(state))) => {
                if let Some(catalog) = &mut self.catalog {
                    catalog.state = state;
                }
                Notice::Verified
            }
            Ok(Reply::Write(Outcome::Unknown)) => Notice::Unknown,
            Ok(Reply::Write(Outcome::Queued)) => Notice::Queued,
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
            if !available() {
                self.abort();
                if rows.button(qa_id(BACK), icons::BACK, t!("Back to plugins"), "", false) && focused {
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
        if self.notice == Notice::Start && self.pending.is_none() {
            self.launch(f, ctx.clone(), None);
        }
        if let Some(review) = &mut self.review {
            let outcome = review.show(rows, self.catalog.as_ref(), self.selected);
            return match outcome {
                controls::Decision::Wait => None,
                controls::Decision::Cancel => {
                    self.review = None;
                    self.suppress = true;
                    Some(Navigation::Focus(BACK))
                }
                controls::Decision::Confirm => {
                    let plan = self.review.take()?.plan;
                    self.launch(f, ctx, Some(plan));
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
            controls::list(rows, self.notice, self.catalog.as_ref())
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
                match catalog.prepare(choice, self.selected) {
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
