//! Read-only transfer summary. Only Downloads owns recovery and queue actions.
use client::download::held::Reason;
use model::{DownloadPhase, DownloadStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Summary {
    Moving((u64, u64)),
    Transfer(&'static str, (u64, u64)),
    Queued(usize),
    Paused,
    PausedFailure,
    Waiting,
    Unverified,
    Review,
    Incomplete,
}

impl Summary {
    fn read(
        moving: Option<(u64, u64)>,
        download: Option<&DownloadStatus>,
        held: Option<(&Reason, bool)>,
        queue_index: Option<usize>,
    ) -> Option<Self> {
        if let Some(bytes) = moving {
            return Some(Self::Moving(bytes));
        }
        if let Some(d) = download.filter(|d| !matches!(d.phase, DownloadPhase::Done | DownloadPhase::Failed)) {
            return Some(Self::Transfer(d.activity(), d.shown()));
        }
        // A saved/queued request supersedes the previous session result.
        if let Some((reason, has_target)) = held {
            return Some(match reason {
                Reason::PausedFailure(_) => Self::PausedFailure,
                Reason::Paused => Self::Paused,
                Reason::Legacy => Self::Unverified,
                _ if !has_target => Self::Unverified,
                Reason::Saved => Self::Waiting,
                _ => Self::Review,
            });
        }
        if let Some(index) = queue_index {
            return Some(Self::Queued(index + 1));
        }
        // Cancellation also reports Failed. Neither this phase nor an error
        // string proves the old request can be retried.
        download
            .filter(|d| d.phase == DownloadPhase::Failed)
            .map(|_| Self::Incomplete)
    }

    fn bytes(self) -> Option<(u64, u64)> {
        match self {
            Self::Moving((done, total)) | Self::Transfer(_, (done, total)) if total > 0 => Some((done.min(total), total)),
            _ => None,
        }
    }

    fn opens_downloads(self) -> bool {
        !matches!(self, Self::Moving(_))
    }
}

/// Return true only when leaving Manage so the old page stops registering actions.
pub(super) fn show(
    bp: &mut super::BigPicture,
    ui: &egui::Ui,
    f: &super::Frame,
    id: model::AppId,
    y: &mut f32,
    width: f32,
) -> bool {
    use super::super::{Tab, handoff, tab_id};
    use super::{compact_row, icons, paint, w};
    use egui::{Id, Rect, pos2, vec2};
    use i18n::t;

    let state = &f.app.state;
    let download = state.downloads.get(&id);
    let Some(summary) = Summary::read(
        state.moving.get(&id).map(|p| (p.done_bytes, p.total_bytes)),
        download,
        state
            .held
            .rows
            .iter()
            .find(|row| row.request.app_id == id)
            .map(|row| (&row.reason, row.request.target.is_some())),
        state.download_queue.iter().position(|app| *app == id),
    ) else {
        return false;
    };

    let mut text = match summary {
        Summary::Moving(_) => t!("Moving game…").to_owned(),
        Summary::Transfer(key, _) => download
            .filter(|d| d.paused)
            .and_then(|_| crate::builtin::downloads::held_ui::pause_error(&state.held, id))
            .unwrap_or_else(|| i18n::tr(key).to_owned()),
        Summary::Queued(n) => t!("Queued · position {n}", n = n),
        Summary::Paused => t!("Paused").to_owned(),
        Summary::PausedFailure => t!("Download failed while paused. Review before resuming.").to_owned(),
        Summary::Waiting => t!("Waiting for the library or automatic downloads").to_owned(),
        Summary::Unverified => t!("The original download location could not be verified.").to_owned(),
        Summary::Review => t!("Review the pending task in Downloads first.").to_owned(),
        Summary::Incomplete => t!("The last download did not finish.").to_owned(),
    };
    let s = f.s;
    let left = f.view.left() + f.pad;
    let bytes = summary.bytes();
    if let Some((done, total)) = bytes {
        text.push_str(&format!("  ·  {} / {}", ui::bytes(done), ui::bytes(total)));
    }
    *y = paint::wrapped(
        ui.painter(),
        pos2(left, *y),
        &text,
        w::font_medium(21.0 * s),
        f.t.text,
        width,
        usize::MAX,
    )
    .bottom()
        + 12.0 * s;
    if let Some((done, total)) = bytes {
        let bar = Rect::from_min_size(pos2(left, *y), vec2(width, 9.0 * s));
        paint::bar(ui, &f.t, bar, done as f32 / total as f32, false);
        *y = bar.bottom() + 12.0 * s;
    }
    if !summary.opens_downloads() {
        return false;
    }
    let row = Rect::from_min_size(pos2(left, *y), vec2(width, 58.0 * s));
    let hit = compact_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-downloads", id)),
        row,
        icons::DOWNLOAD,
        t!("Open Downloads"),
        "",
    );
    *y = row.bottom() + 14.0 * s;
    if hit.activated && ui.is_enabled() && !bp.launch_dialog && handoff::focused(ui.ctx()) {
        // Do not let a second A land on Cancel, Remove or a remembered Resume.
        bp.focus.pause_frame();
        bp.switch_tab(Tab::Downloads, f.now, true);
        bp.focus.current = Some(tab_id(Tab::Downloads));
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_manage_failure_returns_to_selected_game() {
        use crate::bigpicture::{BigPicture, Page, Tab, focus::Place};
        use client::{Event, State};
        use egui::{Id, Rect, pos2, vec2};

        // Model a visible control on two frames: acquire focus, then press A.
        let ctx = egui::Context::default();
        let activate = |bp: &mut BigPicture, key: Id| {
            let rect = Rect::from_min_size(pos2(12.0, 12.0), vec2(120.0, 48.0));
            for press in [false, true] {
                let _ = ctx.run_ui(Default::default(), |ui| {
                    bp.focus.begin(ui, None, press);
                    let other = rect.translate(vec2(0.0, 64.0));
                    assert!(!bp.focus.item(ui, key.with("other"), other, ui.clip_rect(), Place::Page).activated);
                    let hit = bp.focus.item(ui, key, rect, ui.clip_rect(), Place::Page);
                    assert_eq!(hit.activated, press);
                    bp.focus.end(&[key], key);
                });
            }
        };
        let mut bp = BigPicture { active: true, ..Default::default() };
        let mut state = State::default();
        let id = 71u32;
        let tile = Id::unique(("bp-lib", id));
        let manage = Id::unique(("bp-game-manage", id));
        assert!(bp.navigate(&ctx, "library", None));
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        activate(&mut bp, tile);
        bp.open(Page::Game(id), 1.0);
        assert_eq!(bp.page(), Page::Game(id));
        activate(&mut bp, manage);
        bp.open(Page::GameManage(id), 2.0);
        let Page::GameManage(selected) = bp.page() else { panic!("expected Manage") };
        bp.manage.refresh_if_needed(selected, None, &[], false);
        assert_eq!(bp.manage.app_id, Some(id));

        // No move or held request. A failure belongs only to its own game.
        let summary = |s: &State| {
            let index = s.download_queue.iter().position(|app| *app == selected);
            Summary::read(None, s.downloads.get(&selected), None, index)
        };
        let failed = |app_id| Event::Download(DownloadStatus {
            app_id,
            phase: DownloadPhase::Failed,
            ..Default::default()
        });
        state.apply(&failed(72));
        assert_eq!(summary(&state), None);
        state.apply(&Event::DownloadQueue(vec![72, id]));
        assert_eq!(summary(&state), Some(Summary::Queued(2)));
        state.apply(&Event::DownloadQueue(vec![72]));
        state.apply(&failed(id));
        assert_eq!(summary(&state), Some(Summary::Incomplete));
        assert!(summary(&state).unwrap().opens_downloads());
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Game(id));
        assert_eq!(bp.focus.current, Some(manage));
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert_eq!(bp.focus.current, Some(tile));
    }

    #[test]
    fn move_precedes_old_results_and_never_offers_download_actions() {
        let old = DownloadStatus {
            phase: DownloadPhase::Failed,
            ..Default::default()
        };
        let moving = Summary::read(Some((12, 10)), Some(&old), None, None).unwrap();
        assert!(!moving.opens_downloads());
        assert_eq!(moving.bytes(), Some((10, 10)));
        assert_eq!(Summary::Moving((1, 0)).bytes(), None);
    }

    #[test]
    fn verification_uses_disk_counters_even_with_a_held_download() {
        let d = DownloadStatus {
            phase: DownloadPhase::Verifying,
            downloaded: 12,
            download_total: 23,
            disk_done: 3,
            disk_total: 7,
            ..Default::default()
        };
        let summary = Summary::read(None, Some(&d), Some((&Reason::Paused, true)), None).unwrap();
        assert_eq!(summary, Summary::Transfer("Verifying files…", (3, 7)));
        assert!(summary.opens_downloads());
    }

    #[test]
    fn paused_worker_stays_paused_and_unknown_size_has_no_bar() {
        let mut d = DownloadStatus {
            phase: DownloadPhase::Downloading,
            paused: true,
            ..Default::default()
        };
        assert_eq!(Summary::read(None, Some(&d), None, None).unwrap().bytes(), None);
        d.downloaded = 6;
        d.download_total = 12;
        assert_eq!(
            Summary::read(None, Some(&d), None, None),
            Some(Summary::Transfer("Paused", (6, 12)))
        );
        assert!(d.paused);
    }

    #[test]
    fn held_and_queued_rows_supersede_a_failed_attempt() {
        let old = DownloadStatus {
            phase: DownloadPhase::Failed,
            paused: true,
            ..Default::default()
        };
        let row = |reason: &Reason, target| Summary::read(None, Some(&old), Some((reason, target)), None);
        assert_eq!(row(&Reason::PausedFailure(None), true), Some(Summary::PausedFailure));
        assert_eq!(row(&Reason::Paused, true), Some(Summary::Paused));
        assert_eq!(row(&Reason::Saved, true), Some(Summary::Waiting));
        assert_eq!(row(&Reason::Storage("offline".into()), true), Some(Summary::Review));
        assert_eq!(row(&Reason::NotReady, false), Some(Summary::Unverified));
        assert_eq!(Summary::read(None, Some(&old), None, Some(2)), Some(Summary::Queued(3)));
    }

    #[test]
    fn failure_and_cancellation_offer_navigation_only() {
        for message in ["cancelled", "offline"] {
            let d = DownloadStatus {
                phase: DownloadPhase::Failed,
                error: Some(message.into()),
                ..Default::default()
            };
            let summary = Summary::read(None, Some(&d), None, None).unwrap();
            assert_eq!(summary, Summary::Incomplete);
            assert!(summary.opens_downloads());
            assert_eq!(summary.bytes(), None);
        }
    }

    #[test]
    fn idle_and_finished_work_leave_no_stale_controls() {
        let done = DownloadStatus {
            phase: DownloadPhase::Done,
            ..Default::default()
        };
        assert_eq!(Summary::read(None, Some(&done), None, None), None);
        assert_eq!(Summary::read(None, None, None, None), None);
    }
}
