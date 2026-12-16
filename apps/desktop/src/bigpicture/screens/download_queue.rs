//! Big Picture cancellation is a decision about one visible job. A queued
//! removal must never turn into consent to delete an active download.
use super::{AppId, BigPicture, Command, Frame, Id, Kind, Page, Ui, button, heading, icons, paint, pos2, t, w};
use crate::builtin::downloads::held_ui;
use crate::odin_resume::{Input, InputStamp};
use model::{DownloadStatus, SteamId};

use client::download::held::CancelTarget as Target;

fn active_target(id: AppId, worker: Option<(AppId, u64)>, status: Option<&DownloadStatus>) -> Option<Target> {
    let d = status.filter(|d| d.app_id == id && !d.verifying() && held_ui::active_controls(d, worker))?;
    Some(Target::Active { job: worker?.1, paused: d.paused })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Review {
    owner: SteamId,
    id: AppId,
    target: Target,
    online: bool,
    stamp: Option<InputStamp>,
    expired: bool,
}

impl Review {
    fn current(state: &client::State, id: AppId, input: Option<&Input>) -> Option<Self> {
        if state.steam_id == 0 || state.phase != client::state::Phase::LoggedIn || state.download_held(id) {
            return None;
        }
        Some(Self {
            owner: state.steam_id,
            id,
            target: if state.download_queue.contains(&id) {
                if held_ui::worker_active(state, id) { return None; }
                state.held.queued_target()?
            } else {
                active_target(id, state.held.worker(), state.downloads.get(&id))?
            },
            online: state.online(),
            stamp: input.map(Input::stamp),
            expired: false,
        })
    }

    pub(crate) fn observe(&mut self, event: &client::Event) {
        use client::Event;
        // Even two identical lists can represent removal followed by requeue
        // between frames. A reconnect can also finish within one frame.
        self.expired |= match event {
            Event::DownloadQueue(_) => matches!(self.target, Target::Queued { .. }),
            Event::DownloadFinished { app_id, .. } => *app_id == self.id,
            Event::Link(link) => (*link == client::Link::Online) != self.online,
            Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::ConnectionError { .. } => true,
            _ => false,
        };
    }

    fn send(self, input: Option<&Input>, enqueue: impl FnOnce(Command)) {
        if self.expired { return; }
        let cmd = Command::CancelReviewedDownload {
            owner: self.owner, app_id: self.id, expected: self.target, online: self.online,
        };
        match (input, self.stamp) {
            (Some(i), Some(stamp)) => { let _ = i.if_current(stamp, || enqueue(cmd)); }
            (None, None) => enqueue(cmd),
            _ => {}
        }
    }
}

fn deliberate(first: bool, moved: bool, activated: bool, focused: bool, clicked: bool) -> bool {
    !first && !moved && activated && (focused || clicked)
}

fn input(ui: &Ui) -> Option<Input> {
    ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL))
}

fn available(bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
    ui.is_enabled() && !f.app.demo && !f.app.exiting && !bp.launch_dialog
        && bp.menu.is_none() && bp.quick_access.is_none() && super::super::handoff::focused(ui.ctx())
}

pub(super) fn review(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, queued: bool) {
    if available(bp, ui, f) && !bp.focus.moved && ui.ctx().current_pass_index() == 0
        && let Some(review) = Review::current(&f.app.state, id, input(ui).as_ref())
        && matches!(review.target, Target::Queued { .. }) == queued
    {
        bp.open(Page::CancelDownload(review), f.now);
        ui.ctx().request_repaint();
    }
}

pub(super) fn confirm(bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, review: Review) -> f32 {
    let input = input(ui);
    if !available(bp, ui, f) || Review::current(&f.app.state, review.id, input.as_ref()) != Some(review) {
        bp.back(f.now);
        ui.ctx().request_repaint();
        return 0.0;
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let mut y = top + 28.0 * s;
    let (label, warning) = match review.target {
        Target::Queued { .. } => (t!("Remove from queue"), t!("Removing this task may stop automatic updates for this version.")),
        Target::Active { .. } => (t!("Cancel download"), t!("Canceling may delete partial files and stop automatic updates for this version.")),
    };
    heading(ui, f, &mut y, label);
    let name = f.app.state.app_name(review.id).unwrap_or_default();
    let title = format!("#{}  {name}", review.id);
    y = paint::wrapped(ui.painter(), pos2(left, y), &title, w::font_bold(26.0 * s), f.t.text, width, 2).bottom() + 18.0 * s;
    y = paint::wrapped(ui.painter(), pos2(left, y), warning, w::font(23.0 * s), f.t.away, width, 6).bottom() + 36.0 * s;

    let key = Id::unique(("bp-download-review", review.owner, review.id, bp.page_since.to_bits()));
    let back = key.with("back");
    let accept = key.with("accept");
    bp.preferred = Some(back);
    let frame = ui.ctx().cumulative_frame_nr();
    let first = ui.ctx().data_mut(|data| {
        let last = data.get_temp::<u64>(key);
        data.insert_temp(key, frame);
        !last.is_some_and(|n| n == frame || n.saturating_add(1) == frame)
    });
    if first {
        bp.focus.current = Some(back);
        ui.ctx().request_repaint();
    }
    let (_, keep) = button(bp, ui, f, back, pos2(left, y), 220.0 * s, None, t!("Back"), Kind::Primary, None);
    y += 94.0 * s;
    let focused = bp.focus.current == Some(accept);
    let (_, cancel) = button(bp, ui, f, accept, pos2(left, y), 220.0 * s, Some(icons::TRASH), label, Kind::Danger, None);
    let clicked = cancel.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    if keep.activated {
        bp.back(f.now);
    } else if ui.ctx().current_pass_index() == 0 && deliberate(first, bp.focus.moved, cancel.activated, focused, clicked)
    {
        review.send(input.as_ref(), |command| f.app.client.send(command));
        bp.back(f.now);
    }
    y - top + 116.0 * s
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Outcome {
    Failed,
    Canceled,
    Completed,
}

fn outcome(d: &DownloadStatus) -> Outcome {
    if d.phase == model::DownloadPhase::Done && d.error.is_none() {
        return Outcome::Completed;
    }
    let reason = d.error.as_deref().unwrap_or_default().trim();
    if reason.eq_ignore_ascii_case("cancelled") || reason.eq_ignore_ascii_case("canceled") {
        Outcome::Canceled
    } else {
        Outcome::Failed
    }
}

// Don't let eight low-numbered successes hide an actionable failure.
pub(super) fn select_results(history: &mut Vec<&DownloadStatus>) {
    let key = |d: &&DownloadStatus| (outcome(d), d.app_id);
    if history.len() > 8 {
        history.select_nth_unstable_by_key(8, key);
        history.truncate(8);
    }
    history.sort_unstable_by_key(key);
}

fn detail(error: &str) -> String {
    match error.trim() {
        "download failed: error sending request" | "download failed: request timed out" =>
            t!("Temporary network error. You can retry shortly.").to_owned(),
        reason => held_ui::failure_detail(reason),
    }
}

pub(super) fn result_row(bp: &mut BigPicture, ui: &Ui, f: &Frame, d: &DownloadStatus, y: &mut f32) {
    let id = d.app_id;
    let state = &f.app.state;
    let name = state.app_name(id).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("#{id}"));
    let result = outcome(d);
    let manage = result == Outcome::Failed
        && state.apps.as_ref().and_then(|apps| apps.get(&id)).is_some_and(|app| !app.is_dlc())
        && !super::is_soundtrack_app(state, &f.app.local, id);
    let (icon, label) = match result {
        Outcome::Completed => (icons::CHECK, t!("Completed")),
        Outcome::Canceled => (icons::X, t!("Download canceled.")),
        Outcome::Failed if manage => (icons::WARNING, t!("Manage")),
        Outcome::Failed => (icons::WARNING, t!("Failed")),
    };
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let rect = egui::Rect::from_min_size(pos2(left, *y), egui::vec2(width, 62.0 * f.s));
    let key = Id::unique(("bp-dl-done", state.steam_id, id, manage));
    if super::compact_row(bp, ui, f, key, rect, icon, &name, label).activated {
        // Management already checks ownership, installed copy, connectivity
        // and cooldown. Opening the result never sends an install command.
        if manage {
            bp.open(Page::GameManage(id), f.now);
        } else {
            super::open_game(bp, f, id);
        }
    }
    *y = rect.bottom() + 8.0 * f.s;
    if result == Outcome::Failed {
        let reason = detail(d.error.as_deref().unwrap_or_default());
        *y = paint::wrapped(ui.painter(), pos2(left + 16.0 * f.s, *y), &reason, w::font(20.0 * f.s),
            f.t.away, width - 32.0 * f.s, 4).bottom() + 18.0 * f.s;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::DownloadPhase as Phase;

    #[test]
    fn progress_preserves_review_but_pause_replacement_and_publication_do_not() {
        let mut d = DownloadStatus { app_id: 17, phase: Phase::Downloading, ..Default::default() };
        let worker = Some((17, 20));
        let active = active_target(17, worker, Some(&d));
        assert_eq!(active, Some(Target::Active { job: 20, paused: false }));
        d.downloaded = 123;
        assert_eq!(active_target(17, worker, Some(&d)), active);
        assert_ne!(active_target(17, Some((17, 21)), Some(&d)), active);
        d.paused = true;
        assert_ne!(active_target(17, worker, Some(&d)), active);
        assert_eq!(active_target(17, None, Some(&d)), None);
        for phase in [Phase::Verifying, Phase::Finishing, Phase::Done, Phase::Failed, Phase::Queued] {
            d.phase = phase;
            assert_eq!(active_target(17, worker, Some(&d)), None);
        }
    }

    #[test]
    fn no_confirm_on_open_direction_change_or_unfocused_press() {
        assert!(!deliberate(true, false, true, true, true));
        assert!(!deliberate(false, true, true, true, false));
        assert!(!deliberate(false, false, true, false, false));
        assert!(!deliberate(false, false, false, true, false));
        assert!(deliberate(false, false, true, true, false));
        assert!(deliberate(false, false, true, false, true));
    }

    #[test]
    fn disconnect_identical_requeue_and_wake_revoke_pending_cancel() {
        use crate::odin_resume::Action;
        let (input, change) = Input::test_pair();
        let target = Target::Queued { revision: 91 };
        let review = Review { owner: 9, id: 17, target, online: true, stamp: Some(input.stamp()), expired: false };
        let mut sent = Vec::new();
        let mut enqueue = |cmd| sent.push(cmd);
        let mut disconnected = review;
        disconnected.observe(&client::Event::Link(client::Link::Offline));
        disconnected.observe(&client::Event::Link(client::Link::Online));
        disconnected.send(Some(&input), &mut enqueue);
        let mut replaced = review;
        replaced.observe(&client::Event::DownloadQueue(vec![17]));
        replaced.send(Some(&input), &mut enqueue);
        change(Action::PrepareForSleep);
        change(Action::Resume);
        review.send(Some(&input), &mut enqueue);
        assert!(sent.is_empty());
        Review { stamp: Some(input.stamp()), ..review }.send(Some(&input), |cmd| sent.push(cmd));
        assert!(matches!(sent.as_slice(), [Command::CancelReviewedDownload {
            owner: 9, app_id: 17, expected, online: true,
        }] if *expected == target));
    }

    #[test]
    fn forbidden_is_distinct_from_connection_loss_with_or_without_a_legacy_url() {
        let status = "download failed: HTTP status client error (403 Forbidden)";
        let legacy = format!("{status} for url (https://cdn.invalid/depot/1/manifest/2/5/private)");
        let denied = detail(status);
        assert_eq!(denied, t!("The download server refused access (HTTP {code}). Retry later from Downloads.", code = 403));
        assert_eq!(denied, detail(&legacy));
        let network = detail("download failed: error sending request");
        assert_ne!(denied, network);
        assert!(!network.contains("403"));
    }

    #[test]
    fn failures_survive_the_eight_result_limit_and_cancel_is_not_failure() {
        let mut rows: Vec<_> = (1..=11).map(|app_id| DownloadStatus {
            app_id, phase: Phase::Done, ..Default::default()
        }).collect();
        rows[8].phase = Phase::Failed;
        rows[8].error = Some(" Cancelled ".into());
        rows[9].error = Some("timeout".into());
        rows[10].phase = Phase::Failed;
        let mut history: Vec<_> = rows.iter().collect();
        select_results(&mut history);
        assert_eq!(history.iter().map(|d| d.app_id).collect::<Vec<_>>(), [10, 11, 9, 1, 2, 3, 4, 5]);
        assert_eq!(outcome(history[2]), Outcome::Canceled);
        assert_eq!(detail(" "), t!("The last download did not finish."));
    }
}
