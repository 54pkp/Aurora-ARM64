//! Big Picture Cloud Save Conflict Review modal.
//!
//! Safety invariants:
//! - Never auto-resolves a cloud save conflict or silently overwrites saves.
//! - Always opens with focus on `Cancel` (safe, non-destructive default).
//! - Requires an explicit move off `Cancel` and a fresh confirmation press
//!   (never accepts a stale press on the opening frame).
//! - Presents clear local vs cloud metadata (file count, latest modified
//!   timestamp, total size, and drive location: Internal vs SD card).
//! - Disables `Use cloud & back up local first` whenever any conflicting file
//!   has no remote cloud copy (`offline_ui::can_restore_cloud`).

use super::{BigPicture, Dir, Frame, Press, focus::Hit, handoff, paint, screens};
use crate::app::SteamApp;
use egui::{Align2, Color32, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, CloudReport, SteamId};
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
    pub(crate) fn classify(install_dir: &Path, steam_root: &Path, mount_point: Option<&Path>) -> Self {
        if mount_point.is_some_and(is_sd_card_path) || is_sd_card_path(install_dir) {
            return Self::SdCard;
        }
        let _ = steam_root;
        Self::Internal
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
    pub drive: DriveLocation,
    pub can_use_cloud: bool,
}

impl ConflictSummary {
    pub(crate) fn from_report(report: &CloudReport, drive: DriveLocation) -> Self {
        let local_file_count = report.conflicts.len();
        let local_latest_time = report.conflicts.iter().map(|c| c.local_time).max().unwrap_or(0);
        let local_total_bytes = report
            .conflicts
            .iter()
            .fold(0u64, |acc, c| acc.saturating_add(c.local_size));

        let mut cloud_file_count = 0usize;
        let mut cloud_latest_time = 0u64;
        let mut cloud_total_bytes = 0u64;
        for c in &report.conflicts {
            if report.files.iter().any(|f| f.name == c.name) {
                cloud_file_count += 1;
                cloud_latest_time = cloud_latest_time.max(c.cloud_time);
                cloud_total_bytes = cloud_total_bytes.saturating_add(c.cloud_size);
            }
        }

        Self {
            local_file_count,
            local_latest_time,
            local_total_bytes,
            cloud_file_count,
            cloud_latest_time,
            cloud_total_bytes,
            drive,
            can_use_cloud: crate::offline_ui::can_restore_cloud(report),
        }
    }
}

/// Explicit user decisions in the conflict review modal.
/// `Cancel` is always the first option and the default focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConflictAction {
    Cancel,
    KeepLocalUpload,
    UseCloudWithBackup,
    PlayWithoutSyncing,
}

impl ConflictAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cancel => t!("Cancel"),
            Self::KeepLocalUpload => t!("Keep local & upload"),
            Self::UseCloudWithBackup => t!("Use cloud & back up local first"),
            Self::PlayWithoutSyncing => t!("Play without syncing"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Cancel => icons::X,
            Self::KeepLocalUpload => icons::DESKTOP,
            Self::UseCloudWithBackup => icons::DOWNLOAD,
            Self::PlayWithoutSyncing => icons::PLAY,
        }
    }

    fn kind(self) -> paint::Kind {
        match self {
            Self::Cancel => paint::Kind::Secondary,
            Self::KeepLocalUpload => paint::Kind::Primary,
            Self::UseCloudWithBackup => paint::Kind::Secondary,
            Self::PlayWithoutSyncing => paint::Kind::Muted,
        }
    }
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
    if count == 1 {
        t!("1 file").to_string()
    } else {
        t!("{n} files", n = count)
    }
}

pub(crate) fn timestamp_label(unix: u64) -> String {
    if unix == 0 {
        "—".to_string()
    } else {
        ui::date_time(unix)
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
    opened_frame: u64,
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
            opened_frame: frame,
        }
    }

    pub(crate) fn same_receipt(&self, owner: SteamId, app_id: AppId, report: &CloudReport) -> bool {
        self.owner == owner
            && self.app_id == app_id
            && match (&self.report.review, &report.review) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    pub(crate) fn summary(&self) -> ConflictSummary {
        ConflictSummary::from_report(&self.report, self.drive)
    }

    pub(crate) fn actions(&self) -> Vec<ConflictAction> {
        available_actions(
            crate::offline_ui::can_restore_cloud(&self.report),
            self.held_launch.is_some(),
        )
    }

    pub(crate) fn armed(&self, frame: u64) -> bool {
        frame > self.opened_frame
    }

    pub(crate) fn move_focus(&mut self, dir: Dir) {
        let actions = self.actions();
        let Some(pos) = actions.iter().position(|a| *a == self.focused) else {
            self.focused = ConflictAction::Cancel;
            return;
        };
        let next = match dir {
            // Clamp at ends so pressing Left/Up from Cancel never wraps onto a destructive action.
            Dir::Left | Dir::Up => pos.saturating_sub(1),
            Dir::Right | Dir::Down => (pos + 1).min(actions.len().saturating_sub(1)),
        };
        self.focused = actions[next];
    }

    pub(crate) fn handle_press(&mut self, press: Press, frame: u64) -> Option<ConflictAction> {
        match press {
            // Back/Escape always cancels safely, even on the opening frame.
            Press::B => Some(ConflictAction::Cancel),
            Press::Move(dir) => {
                self.move_focus(dir);
                None
            }
            Press::A => {
                if !self.armed(frame) {
                    return None;
                }
                let actions = self.actions();
                if !actions.contains(&self.focused) {
                    self.focused = ConflictAction::Cancel;
                    return None;
                }
                Some(self.focused)
            }
            _ => None,
        }
    }
}

/// Controller for Big Picture's Cloud Save Conflict Review modal.
#[derive(Default)]
pub(crate) struct ReviewModal {
    session: Option<ReviewSession>,
}

impl ReviewModal {
    pub(crate) fn is_open(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn close(&mut self) {
        self.session = None;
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
        if owner == 0
            || report.conflicts.is_empty()
            || !report.errors.is_empty()
            || report.review.is_none()
        {
            return;
        }
        if self.session.as_ref().is_some_and(|s| {
            s.held_launch.is_none() && s.install_dir == install_dir && s.same_receipt(owner, app_id, &report)
        }) {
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

    /// Synchronize with a launch-held conflict from `Library::cloud_hold`.
    pub(crate) fn sync_launch_hold(
        &mut self,
        owner: SteamId,
        hold: Option<(AppId, PathBuf, CloudReport, client::LaunchArgs, DriveLocation)>,
        frame: u64,
    ) {
        match hold {
            Some((app_id, install_dir, report, args, drive)) => {
                if owner == 0
                    || report.conflicts.is_empty()
                    || !report.errors.is_empty()
                    || report.review.is_none()
                {
                    if self.session.as_ref().is_some_and(|s| s.held_launch.is_some()) {
                        self.session = None;
                    }
                    return;
                }
                let same = self.session.as_ref().is_some_and(|s| {
                    s.held_launch.is_some()
                        && s.install_dir == install_dir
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
    pub(crate) fn revalidate<'a>(
        &mut self,
        owner: SteamId,
        live: bool,
        syncing: impl Fn(AppId) -> bool,
        playing: Option<AppId>,
        launching: Option<AppId>,
        latest_report: impl Fn(AppId) -> Option<&'a CloudReport>,
    ) {
        let Some(session) = &self.session else { return };
        if owner == 0
            || !live
            || session.owner != owner
            || syncing(session.app_id)
            || playing == Some(session.app_id)
            || launching == Some(session.app_id)
        {
            self.session = None;
            return;
        }
        if session.held_launch.is_none() {
            let valid = latest_report(session.app_id).is_some_and(|rep| {
                !rep.conflicts.is_empty()
                    && rep.errors.is_empty()
                    && session.same_receipt(owner, session.app_id, rep)
            });
            if !valid {
                self.session = None;
            }
        }
    }

    pub(crate) fn handle_press(&mut self, press: Press, frame: u64) -> Option<ConflictAction> {
        self.session.as_mut()?.handle_press(press, frame)
    }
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
    let owner = app.state.steam_id;
    let live = !app.demo && crate::offline_ui::cloud_live(&app.state);
    let hold_snapshot = if live && owner != 0 {
        screens::with_library(app, actions, |lib, _| lib.cloud_hold_snapshot()).flatten()
    } else {
        None
    };

    if let Some((app_id, report, args)) = hold_snapshot {
        match resolve_hold_install_dir(app, app_id, &args) {
            Ok(Some(dir)) => {
                let drive = DriveLocation::for_install(app, &dir);
                bp.cloud_conflict
                    .sync_launch_hold(owner, Some((app_id, dir, report, args, drive)), frame);
            }
            Ok(None) => {
                bp.cloud_conflict.sync_launch_hold(owner, None, frame);
            }
            Err(error) => {
                // Selected drive disappeared: clear hold, notify user, never fall back to another copy.
                screens::with_library(app, actions, |lib, _| lib.clear_cloud_hold(app_id));
                bp.cloud_conflict.sync_launch_hold(owner, None, frame);
                actions.push(extensions::Action::Toast(i18n::tr_dyn(&error).into()));
            }
        }
    } else {
        bp.cloud_conflict.sync_launch_hold(owner, None, frame);
    }

    bp.cloud_conflict.revalidate(
        owner,
        live,
        |id| app.state.cloud_syncing.contains(&id),
        app.state.playing,
        app.state.launching,
        |id| app.state.cloud.get(&id),
    );
    if bp.cloud_conflict.is_open() {
        bp.menu = None;
        bp.quick_access = None;
    }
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
    if !bp.cloud_conflict.is_open() {
        return;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let window_focused = handoff::focused(ui.ctx()) && !bp.launch_dialog && !f.app.exiting;
    let mut chosen = None;
    if window_focused {
        for &(press, _) in presses {
            if let Some(action) = bp.cloud_conflict.handle_press(press, frame) {
                chosen = Some(action);
                break;
            }
        }
    }

    let Some(session) = bp.cloud_conflict.session.as_mut() else { return };
    let armed = session.armed(frame);
    if !armed {
        ui.ctx().request_repaint();
    }
    let summary = session.summary();
    let actions = session.actions();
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

    let s = f.s;
    let t = &f.t;
    let p = ui.painter();

    // Dim full screen behind the review card.
    p.rect_filled(screen, 0.0, Color32::from_black_alpha(204));

    let max_card_w = (screen.width() - 2.0 * f.pad).max(320.0 * s);
    let card_w = max_card_w.min(980.0 * s);
    let max_files = if screen.height() >= 840.0 * s { 4 } else { 3 };
    let shown_files = session.report.conflicts.len().min(max_files);
    let extra_files = session.report.conflicts.len().saturating_sub(shown_files);

    // Compute card layout height cleanly for Deck (1280x800) and desktop monitors.
    let inner_pad = 28.0 * s;
    let header_h = 66.0 * s;
    let subtitle_h = 44.0 * s;
    let compare_h = 156.0 * s;
    let file_row_h = 34.0 * s;
    let files_block_h = if shown_files > 0 {
        shown_files as f32 * file_row_h + if extra_files > 0 { 24.0 * s } else { 0.0 } + 16.0 * s
    } else {
        0.0
    };
    let backup_note_h = 42.0 * s;
    let buttons_block_h = 132.0 * s;
    let total_h = (inner_pad * 2.0
        + header_h
        + subtitle_h
        + compare_h
        + files_block_h
        + backup_note_h
        + buttons_block_h)
        .min((screen.height() - 96.0 * s).max(400.0 * s));

    let card = Rect::from_center_size(
        pos2(screen.center().x, screen.center().y - 16.0 * s),
        vec2(card_w, total_h),
    );
    paint::shadow(p, card, 18.0 * s, s, 0.9, Color32::from_black_alpha(220));
    p.rect_filled(card, paint::radius(18.0 * s), t.raised);
    p.rect_stroke(
        card,
        paint::radius(18.0 * s),
        Stroke::new(1.5 * s, t.away.gamma_multiply(0.65)),
        StrokeKind::Inside,
    );

    let inner = card.shrink(inner_pad);
    let mut y = inner.top();

    // ---- Header + Drive Location badge ----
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
    let title_w = (drive_badge.left() - title_x - 16.0 * s).max(120.0 * s);
    paint::line(
        p,
        pos2(title_x, y + 4.0 * s),
        Align2::LEFT_TOP,
        t!("Steam Cloud conflict"),
        w::font_bold(26.0 * s),
        t.text,
        title_w,
    );
    paint::line(
        p,
        pos2(title_x, y + 36.0 * s),
        Align2::LEFT_TOP,
        &game_name,
        w::font_semibold(18.0 * s),
        t.text_dim,
        title_w,
    );
    y += header_h;

    // ---- Guidance text ----
    y = paint::wrapped(
        p,
        pos2(inner.left(), y),
        t!("Check that these saves belong to this account. Uploading local saves can replace files in Steam Cloud."),
        w::font(17.5 * s),
        t.text_dim,
        inner.width(),
        2,
    )
    .bottom()
        + 14.0 * s;

    // ---- Side-by-side Local vs Cloud metadata comparison ----
    let gap = 16.0 * s;
    let col_w = (inner.width() - gap) / 2.0;
    let local_rect = Rect::from_min_size(pos2(inner.left(), y), vec2(col_w, compare_h));
    let cloud_rect = Rect::from_min_size(pos2(local_rect.right() + gap, y), vec2(col_w, compare_h));

    paint_meta_card(
        p,
        t,
        s,
        local_rect,
        icons::DESKTOP,
        t!("Local saves"),
        &[
            (t!("Files"), file_count_label(summary.local_file_count)),
            (t!("Modified"), timestamp_label(summary.local_latest_time)),
            (t!("Total size"), ui::bytes(summary.local_total_bytes)),
            (t!("Drive location"), summary.drive.label().to_string()),
        ],
        t.accent,
    );

    let cloud_files_val = if summary.cloud_file_count == 0 {
        t!("No cloud copy").to_string()
    } else {
        file_count_label(summary.cloud_file_count)
    };
    let cloud_size_val = if summary.cloud_file_count == 0 {
        "—".to_string()
    } else {
        ui::bytes(summary.cloud_total_bytes)
    };
    paint_meta_card(
        p,
        t,
        s,
        cloud_rect,
        icons::CLOUD_CHECK,
        t!("Cloud saves"),
        &[
            (t!("Files"), cloud_files_val),
            (t!("Modified"), timestamp_label(summary.cloud_latest_time)),
            (t!("Total size"), cloud_size_val),
            (t!("Storage"), t!("Steam Cloud").to_string()),
        ],
        if summary.can_use_cloud { t.accent_2 } else { t.away },
    );
    y = local_rect.bottom() + 14.0 * s;

    // ---- Conflicting files preview ----
    if shown_files > 0 {
        for c in session.report.conflicts.iter().take(shown_files) {
            let row = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), file_row_h - 4.0 * s));
            p.rect_filled(row, paint::radius(8.0 * s), t.surface);
            let short = c.name.rsplit(['/', '%']).next().unwrap_or(&c.name);
            let name_w = (row.width() * 0.34).max(120.0 * s);
            paint::line(
                p,
                pos2(row.left() + 12.0 * s, row.center().y),
                Align2::LEFT_CENTER,
                short,
                w::font_semibold(15.5 * s),
                t.text,
                name_w,
            );
            let local_desc = format!("{} · {}", timestamp_label(c.local_time), ui::bytes(c.local_size));
            let cloud_desc = if session.report.files.iter().any(|f| f.name == c.name) {
                format!("{} · {}", timestamp_label(c.cloud_time), ui::bytes(c.cloud_size))
            } else {
                t!("No cloud copy").to_string()
            };
            let detail_x = row.left() + 12.0 * s + name_w + 12.0 * s;
            let detail_w = ((row.right() - detail_x - 20.0 * s) / 2.0).max(80.0 * s);
            paint::line(
                p,
                pos2(detail_x, row.center().y),
                Align2::LEFT_CENTER,
                &local_desc,
                w::font(14.5 * s),
                t.text_dim,
                detail_w,
            );
            let has_remote = session.report.files.iter().any(|f| f.name == c.name);
            paint::line(
                p,
                pos2(detail_x + detail_w + 10.0 * s, row.center().y),
                Align2::LEFT_CENTER,
                &cloud_desc,
                w::font(14.5 * s),
                if has_remote { t.text_dim } else { t.away },
                detail_w,
            );
            y += file_row_h;
        }
        if extra_files > 0 {
            paint::line(
                p,
                pos2(inner.left() + 4.0 * s, y),
                Align2::LEFT_TOP,
                &t!("and {n} more files", n = extra_files),
                w::font(15.0 * s),
                t.text_faint,
                inner.width(),
            );
            y += 22.0 * s;
        }
        y += 8.0 * s;
    }

    // ---- Non-destructive backup guarantee note ----
    let (note_icon, note_text, note_color) = if summary.can_use_cloud {
        (
            icons::SHIELD,
            t!("Before overwriting local saves, Aurora copies conflicting files to a timestamped rollback backup."),
            t.text_dim,
        )
    } else {
        (
            icons::WARNING,
            t!("Some conflicting files have no cloud copy. Review them before uploading, or cancel to leave saves untouched."),
            t.away,
        )
    };
    p.text(
        pos2(inner.left(), y + 10.0 * s),
        Align2::LEFT_CENTER,
        note_icon,
        w::font(18.0 * s),
        note_color,
    );
    y = paint::wrapped(
        p,
        pos2(inner.left() + 26.0 * s, y),
        note_text,
        w::font(15.5 * s),
        note_color,
        inner.width() - 26.0 * s,
        2,
    )
    .bottom()
        + 16.0 * s;

    // ---- Action buttons (Cancel focused by default) ----
    let btn_h = 54.0 * s;
    let btn_gap = 12.0 * s;
    let widths: Vec<f32> = actions
        .iter()
        .map(|a| paint::pill_width(ui, true, a.label(), s * 0.88).min(inner.width()))
        .collect();
    let mut rows = 1usize;
    let mut row_x = 0.0f32;
    for &bw in &widths {
        if row_x > 0.0 && row_x + bw > inner.width() + 1.0 {
            rows += 1;
            row_x = 0.0;
        }
        row_x += bw + btn_gap;
    }
    let needed_h = rows as f32 * btn_h + (rows.saturating_sub(1)) as f32 * btn_gap;
    let mut bx = inner.left();
    let mut by = y.min((inner.bottom() - needed_h).max(inner.top()));
    for (action, bw) in actions.into_iter().zip(widths) {
        let label = action.label();
        if bx > inner.left() && bx + bw > inner.right() + 1.0 {
            bx = inner.left();
            by += btn_h + btn_gap;
        }
        let rect = Rect::from_min_size(pos2(bx, by), vec2(bw, btn_h));
        let resp = ui.interact(rect, Id::unique(("bp-cloud-conflict-btn", app_id, action as u8)), Sense::click());
        if resp.hovered() && ui.input(|i| i.pointer.delta().length_sq() > 0.0) {
            session.focused = action;
        }
        let is_focused = session.focused == action;
        let hit = Hit {
            focused: is_focused,
            activated: false,
            glow: if is_focused { 1.0 } else if resp.hovered() { 0.45 } else { 0.0 },
            response: None,
        };
        let drawn = paint::pill(ui, t, rect, Some(action.icon()), label, action.kind(), &hit, s * 0.88, None);
        if is_focused {
            ui.painter().rect_stroke(
                drawn.expand(4.0 * s),
                paint::radius(drawn.height() / 2.0 + 4.0 * s),
                Stroke::new(3.0 * s, t.accent),
                StrokeKind::Outside,
            );
        }
        if resp.clicked() && window_focused && (armed || action == ConflictAction::Cancel) {
            chosen = Some(action);
        }
        bx = rect.right() + btn_gap;
    }

    if let Some(action) = chosen {
        let Some(session) = bp.cloud_conflict.take() else { return };
        if session.held_launch.is_some() {
            screens::with_library(f.app, f.actions, |lib, _| lib.clear_cloud_hold(session.app_id));
        }
        match action {
            ConflictAction::Cancel => {}
            ConflictAction::KeepLocalUpload => {
                let names: Vec<String> = session.report.conflicts.iter().map(|c| c.name.clone()).collect();
                f.app.client.resolve_cloud(
                    &session.report,
                    session.install_dir,
                    names,
                    vec![],
                    session.held_launch,
                );
            }
            ConflictAction::UseCloudWithBackup => {
                if crate::offline_ui::can_restore_cloud(&session.report) {
                    let names: Vec<String> = session.report.conflicts.iter().map(|c| c.name.clone()).collect();
                    f.app.client.resolve_cloud(
                        &session.report,
                        session.install_dir,
                        vec![],
                        names,
                        session.held_launch,
                    );
                }
            }
            ConflictAction::PlayWithoutSyncing => {
                if let Some(args) = session.held_launch {
                    f.app.client.send(client::Command::LaunchWithoutCloud {
                        app_id: session.app_id,
                        install_dir: session.install_dir,
                        args: args.without_automatic_cloud(),
                    });
                }
            }
        }
        ui.ctx().request_repaint();
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_meta_card(
    p: &egui::Painter,
    t: &ui::Theme,
    s: f32,
    rect: Rect,
    icon: &str,
    title: &str,
    rows: &[(&str, String)],
    accent: Color32,
) {
    p.rect_filled(rect, paint::radius(12.0 * s), t.surface);
    p.rect_stroke(
        rect,
        paint::radius(12.0 * s),
        Stroke::new(1.0 * s, accent.gamma_multiply(0.45)),
        StrokeKind::Inside,
    );
    let inner = rect.shrink(14.0 * s);
    p.text(
        pos2(inner.left(), inner.top() + 11.0 * s),
        Align2::LEFT_CENTER,
        icon,
        w::font(20.0 * s),
        accent,
    );
    paint::line(
        p,
        pos2(inner.left() + 28.0 * s, inner.top()),
        Align2::LEFT_TOP,
        title,
        w::font_bold(18.0 * s),
        t.text,
        inner.width() - 28.0 * s,
    );
    let mut ry = inner.top() + 34.0 * s;
    let label_w = inner.width() * 0.42;
    let value_w = inner.width() - label_w - 8.0 * s;
    for (k, v) in rows {
        paint::line(
            p,
            pos2(inner.left(), ry),
            Align2::LEFT_TOP,
            k,
            w::font(15.0 * s),
            t.text_dim,
            label_w,
        );
        paint::line(
            p,
            pos2(inner.right(), ry),
            Align2::RIGHT_TOP,
            v,
            w::font_semibold(15.0 * s),
            t.text,
            value_w,
        );
        ry += 24.0 * s;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::{CloudConflict, CloudFile};

    fn sample_report(include_remote: bool) -> CloudReport {
        let conflicts = vec![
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
                CloudFile { raw: "saves/slot1.sav".into(), name: "saves/slot1.sav".into(), size: 2_048, time: 1_767_222_000 },
                CloudFile { raw: "profile.dat".into(), name: "profile.dat".into(), size: 1_536, time: 1_767_225_600 },
            ]
        } else {
            vec![CloudFile { raw: "saves/slot1.sav".into(), name: "saves/slot1.sav".into(), size: 2_048, time: 1_767_222_000 }]
        };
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

        // Pressing Left/Up from Cancel clamps on Cancel (never wraps to destructive action).
        assert_eq!(modal.handle_press(Press::Move(Dir::Left), 11), None);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));
        assert_eq!(modal.handle_press(Press::Move(Dir::Up), 11), None);
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Pressing A on the next frame with default focus chooses Cancel (non-destructive).
        assert_eq!(modal.handle_press(Press::A, 11), Some(ConflictAction::Cancel));
        // Pressing B always cancels safely even on the opening frame.
        assert_eq!(modal.handle_press(Press::B, 10), Some(ConflictAction::Cancel));
    }

    #[test]
    fn conflict_modal_navigates_explicit_actions_and_respects_cloud_copy_guard() {
        let mut modal = ReviewModal::default();
        modal.open_manual(
            76561198000000001,
            440,
            PathBuf::from("/home/user/.local/share/Steam/steamapps/common/Game"),
            sample_report(true),
            DriveLocation::Internal,
            5,
        );
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Move right -> Keep local & upload.
        assert_eq!(modal.handle_press(Press::Move(Dir::Right), 6), None);
        assert_eq!(modal.focused(), Some(ConflictAction::KeepLocalUpload));
        assert_eq!(modal.handle_press(Press::A, 6), Some(ConflictAction::KeepLocalUpload));

        // Move right -> Use cloud & back up local first.
        assert_eq!(modal.handle_press(Press::Move(Dir::Right), 7), None);
        assert_eq!(modal.focused(), Some(ConflictAction::UseCloudWithBackup));
        assert_eq!(modal.handle_press(Press::A, 7), Some(ConflictAction::UseCloudWithBackup));

        // Pressing B from a destructive focus still cancels safely.
        assert_eq!(modal.handle_press(Press::B, 7), Some(ConflictAction::Cancel));

        // When any conflicting file has no cloud copy, UseCloudWithBackup is unavailable.
        let mut local_only = ReviewModal::default();
        local_only.open_manual(
            76561198000000001,
            440,
            PathBuf::from("/home/user/.local/share/Steam/steamapps/common/Game"),
            sample_report(false),
            DriveLocation::Internal,
            20,
        );
        assert_eq!(local_only.focused(), Some(ConflictAction::Cancel));
        local_only.handle_press(Press::Move(Dir::Right), 21);
        assert_eq!(local_only.focused(), Some(ConflictAction::KeepLocalUpload));
        local_only.handle_press(Press::Move(Dir::Right), 21);
        assert_eq!(local_only.focused(), Some(ConflictAction::KeepLocalUpload));
    }

    #[test]
    fn new_receipt_resets_focus_back_to_cancel() {
        let mut modal = ReviewModal::default();
        let dir = PathBuf::from("/run/media/sd0/SteamLibrary/steamapps/common/Game");
        modal.open_manual(76561198000000001, 440, dir.clone(), sample_report(true), DriveLocation::SdCard, 1);
        modal.handle_press(Press::Move(Dir::Right), 2);
        modal.handle_press(Press::Move(Dir::Right), 2);
        assert_eq!(modal.focused(), Some(ConflictAction::UseCloudWithBackup));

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
        assert!(!partial.can_use_cloud);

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
        let report = sample_report(true);
        let mut modal = ReviewModal::default();

        modal.sync_launch_hold(
            owner,
            Some((440, dir.clone(), report.clone(), client::LaunchArgs::user(String::new()), DriveLocation::SdCard)),
            10,
        );
        assert!(modal.is_open());
        assert_eq!(modal.focused(), Some(ConflictAction::Cancel));

        // Walk across all 4 launch-held actions: Cancel -> KeepLocalUpload -> UseCloudWithBackup -> PlayWithoutSyncing.
        modal.handle_press(Press::Move(Dir::Right), 11);
        assert_eq!(modal.focused(), Some(ConflictAction::KeepLocalUpload));
        modal.handle_press(Press::Move(Dir::Right), 11);
        assert_eq!(modal.focused(), Some(ConflictAction::UseCloudWithBackup));
        modal.handle_press(Press::Move(Dir::Right), 11);
        assert_eq!(modal.focused(), Some(ConflictAction::PlayWithoutSyncing));

        // Re-syncing the same receipt keeps the current focus.
        modal.sync_launch_hold(
            owner,
            Some((440, dir.clone(), report.clone(), client::LaunchArgs::user(String::new()), DriveLocation::SdCard)),
            12,
        );
        assert_eq!(modal.focused(), Some(ConflictAction::PlayWithoutSyncing));

        // Switching accounts or going offline closes the modal safely.
        modal.revalidate(owner + 1, true, |_| false, None, None, |_| Some(&report));
        assert!(!modal.is_open());

        // Manual review closes if the underlying report receipt changes or conflicts clear.
        modal.open_manual(owner, 440, dir, report.clone(), DriveLocation::SdCard, 20);
        assert!(modal.is_open());
        let newer = sample_report(true);
        modal.revalidate(owner, true, |_| false, None, None, |_| Some(&newer));
        assert!(!modal.is_open());
    }
}
