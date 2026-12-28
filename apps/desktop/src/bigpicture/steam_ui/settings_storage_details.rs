//! An inert contract for M5 Storage library details, not a drive/mount authority.
//! A visible row passes the exact library-root PathBuf from the host's received
//! storage cache. Never parse a localized label, numeric row, drive index or AppId.

use std::path::{Path, PathBuf};
use std::time::Instant;

/// Real identity attested by the same background scan as the capacity/cards.
/// A mountinfo row alone is insufficient: the verified canonical root and
/// inode/device retire a replacement even at the same display spelling.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct MountInstance {
    pub(super) canonical: PathBuf,
    pub(super) dev: u64,
    pub(super) inode: u64,
    pub(super) mount: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct VolumeKey {
    pub(super) root: PathBuf,
    pub(super) mount: MountInstance,
    pub(super) receipt: Instant,
}

impl VolumeKey {
    pub(super) fn same_instance(&self, other: &Self) -> bool {
        self.root == other.root && self.mount == other.mount
    }

    pub(super) fn tab_id(&self) -> Id {
        Id::unique(("bp-storage-volume-tab", self))
    }
}

pub(super) struct VolumeTab {
    pub(super) key: VolumeKey,
    pub(super) title: String,
    pub(super) capacity: String,
    pub(super) preferred: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReadOnlyLibrarySelection {
    receipt: Instant,
    root: PathBuf,
    volume: Option<VolumeKey>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unavailable {
    NoUsableSnapshot,
    SnapshotChanged,
    RootMissing,
    DuplicateRoot,
}

impl ReadOnlyLibrarySelection {
    pub(crate) fn from_visible_row(receipt: Instant, authoritative_root: &Path) -> Self {
        Self {
            receipt,
            root: authoritative_root.to_owned(),
            volume: None,
        }
    }

    pub(super) fn from_volume(volume: &VolumeKey) -> Self {
        Self {
            receipt: volume.receipt,
            root: volume.root.clone(),
            volume: Some(volume.clone()),
        }
    }

    pub(super) fn volume(&self) -> Option<&VolumeKey> {
        self.volume.as_ref()
    }

    pub(super) fn row_key(&self) -> String {
        match &self.volume {
            Some(key) => format!("{}-{:x}", entry_key(&self.root), key.tab_id().value()),
            None => entry_key(&self.root),
        }
    }

    pub(super) fn row_id(&self) -> Id {
        Id::unique(("bp-set-row", STORAGE, self.row_key().as_str()))
    }

    pub(super) fn receipt(&self) -> Instant { self.receipt }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Host supplies Some(receipt) only for the same received and usable
    /// display snapshot. An in-flight/stale/invalidated cache supplies None.
    /// No fall back to the first row, fuzzy labels, paths under the same mount,
    /// a replacement receipt, or a newly inserted device at the same root.
    pub(crate) fn resolve<'a, T>(
        &self,
        usable_receipt: Option<Instant>,
        entries: &'a [T],
        library_root: impl for<'b> Fn(&'b T) -> &'b Path,
    ) -> Result<&'a T, Unavailable> {
        if self.root.as_os_str().is_empty()
            || self.root.components().any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Unavailable::RootMissing);
        }
        let receipt = usable_receipt.ok_or(Unavailable::NoUsableSnapshot)?;
        if receipt != self.receipt {
            return Err(Unavailable::SnapshotChanged);
        }
        let mut matches = entries
            .iter()
            .filter(|entry| library_root(entry) == self.root);
        let entry = matches.next().ok_or(Unavailable::RootMissing)?;
        if matches.next().is_some() {
            return Err(Unavailable::DuplicateRoot);
        }
        Ok(entry)
    }
}

use egui::{Id, Rect, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place};
use super::super::paint;
use super::super::steam_skin::{SpPalette, SpTypography};
use super::super::steam_ui::primitives;
use super::{STORAGE, StorageEntry, storage_top_apps};

pub(super) fn entry_key(root: &Path) -> String {
    use std::fmt::Write;
    // Injective platform byte spelling; not display() or a filesystem lookup.
    let mut key = String::from("storage-details-");
    for byte in root.as_os_str().as_encoded_bytes() {
        let _ = write!(&mut key, "{byte:02x}");
    }
    key
}

pub(super) fn entry_id(root: &Path) -> Id {
    Id::unique(("bp-set-row", STORAGE, entry_key(root).as_str()))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StorageCopyRow {
    pub(super) volume: ReadOnlyLibrarySelection,
    pub(super) app_id: model::AppId,
    pub(super) install_dir: PathBuf,
}

impl StorageCopyRow {
    pub(super) fn row_key(&self) -> String {
        format!("{}-game-{}-{:x}", self.volume.row_key(), self.app_id,
            Id::unique(&self.install_dir).value())
    }

    pub(super) fn row_id(&self) -> Id {
        Id::unique(("bp-set-row", STORAGE, self.row_key().as_str()))
    }

    pub(super) fn same_card(&self, current: &Self) -> bool {
        self.app_id == current.app_id && self.install_dir == current.install_dir
            && self.volume.volume().zip(current.volume.volume())
                .is_some_and(|(old, new)| old.same_instance(new))
    }
}

pub(super) fn back_id() -> Id {
    Id::unique(("bp-storage-details", "back"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CachedCopy {
    pub app_id: model::AppId,
    pub name: String,
    pub base_bytes: u64,
    pub install_dir: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GameLine {
    pub app_id: model::AppId,
    pub name: String,
    pub bytes: u64,
}

pub(super) struct DetailView {
    pub library: String,
    pub summary: String,
    pub games: Vec<GameLine>,
}

pub(super) struct BodyResult {
    pub next_y: f32,
    pub back: bool,
    pub manage: bool,
    pub media: Option<StorageMediaAction>,
}

/// Media quantities are independently received, not subtracted from "Other"
/// or added to physical capacity. Unknown and a measured empty directory differ.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StorageMediaAction {
    Screenshots, Recordings, Background, RecordingSettings,
}

impl StorageMediaAction {
    pub(super) const BROWSE: [Self; 3] = [Self::Screenshots, Self::Recordings, Self::Background];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Screenshots => t!("Screenshots"),
            Self::Recordings => t!("Recordings"),
            Self::Background => t!("Background recording"),
            Self::RecordingSettings => t!("Game Recording"),
        }
    }

    pub(super) fn row_key(self, selected: &ReadOnlyLibrarySelection) -> String {
        let suffix = match self {
            Self::Screenshots => "screenshots",
            Self::Recordings => "recordings",
            Self::Background => "background",
            Self::RecordingSettings => "recording-settings",
        };
        format!("{}-storage-media-{suffix}", selected.row_key())
    }

    pub(super) fn root_id(self, selected: &ReadOnlyLibrarySelection) -> Id {
        Id::unique(("bp-set-row", STORAGE, self.row_key(selected).as_str()))
    }

    pub(super) fn detail_id(self, selected: &ReadOnlyLibrarySelection) -> Id {
        Id::unique(("bp-storage-media-detail", self.row_key(selected)))
    }
}

#[derive(Clone, Debug)]
pub(super) struct StorageMediaRow {
    pub(super) action: StorageMediaAction,
    pub(super) measured: Option<(u64, u64)>,
    pub(super) reason: &'static str,
    pub(super) enabled: bool,
}

impl StorageMediaRow {
    pub(super) fn value(&self) -> String {
        self.measured.map_or_else(|| self.reason.to_owned(), |(count, bytes)| {
            format!("{count} · {}", ui::bytes(bytes))
        })
    }
}

pub(super) fn storage_media_row(
    action: StorageMediaAction, quantities: &[(StorageMediaAction, u64, u64)],
    available: bool, reason: &'static str,
) -> StorageMediaRow {
    let mut matches = quantities.iter().filter(|(kind, _, _)| *kind == action);
    let measured = available.then(|| matches.next().filter(|_| matches.next().is_none())
        .map(|&(_, count, bytes)| (count, bytes))).flatten();
    StorageMediaRow {
        action,
        measured,
        reason,
        enabled: available && (measured.is_some() || action == StorageMediaAction::RecordingSettings),
    }
}

/// A root-page receipt, not an index into a sorted list or stale cache.
pub(super) enum VolumeSnapshot<'a> {
    Scanning,
    Expired,
    Unavailable,
    RootMissing,
    Duplicate,
    Ready { receipt: Instant, entries: &'a [StorageEntry] },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VolumeUsage {
    // Games, shaders, compatdata, Workshop, other on this volume, free.
    observed: [Option<u64>; 6],
    omitted_copies: usize,
}

impl VolumeUsage {
    fn from_entry(entry: &StorageEntry, omitted_copies: usize) -> Self {
        let b = &entry.breakdown;
        // The breakdown's unavailable fallback is all zero with no free-space
        // observation. Neither it nor the host's separate fallback free value
        // proves an empty folder or a full volume.
        let Some(free) = b.free_space_bytes.filter(|_| b.library == entry.path) else {
            return Self { omitted_copies, ..Self::default() };
        };
        let occupied = [b.games_bytes, b.shader_cache_bytes, b.compat_prefixes_bytes, b.workshop_bytes];
        let total = entry.mount_summary.total_bytes;
        // The legacy host substitutes total_accounted_bytes when fs4 has no
        // total. Only a distinct total can attest the residual "Other".
        let other = (total != b.total_accounted_bytes()).then_some(total)
            .and_then(|total| total.checked_sub(free))
            .and_then(|used| occupied.into_iter().try_fold(used, u64::checked_sub));
        Self {
            observed: [Some(occupied[0]), Some(occupied[1]), Some(occupied[2]), Some(occupied[3]), other, Some(free)],
            omitted_copies,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VolumeIssue {
    Scanning,
    Expired,
    Unavailable,
    RootMissing,
    Duplicate,
}

fn observed_detail(
    selected: &ReadOnlyLibrarySelection,
    snapshot: VolumeSnapshot<'_>,
    summarize: impl FnOnce(&StorageEntry) -> String,
) -> Result<(DetailView, VolumeUsage), VolumeIssue> {
    let (receipt, entries) = match snapshot {
        VolumeSnapshot::Scanning => return Err(VolumeIssue::Scanning),
        VolumeSnapshot::Expired => return Err(VolumeIssue::Expired),
        VolumeSnapshot::Unavailable => return Err(VolumeIssue::Unavailable),
        VolumeSnapshot::RootMissing => return Err(VolumeIssue::RootMissing),
        VolumeSnapshot::Duplicate => return Err(VolumeIssue::Duplicate),
        VolumeSnapshot::Ready { receipt, entries } => (receipt, entries),
    };
    let entry = selected.resolve(Some(receipt), entries, |e| e.path.as_path()).map_err(|e| match e {
        Unavailable::NoUsableSnapshot => VolumeIssue::Unavailable,
        Unavailable::SnapshotChanged => VolumeIssue::Expired,
        Unavailable::RootMissing => VolumeIssue::RootMissing,
        Unavailable::DuplicateRoot => VolumeIssue::Duplicate,
    })?;
    let (games, omitted) = storage_top_apps::detail_games(entry);
    Ok((DetailView {
        library: entry.path.display().to_string(),
        summary: summarize(entry),
        games,
    }, VolumeUsage::from_entry(entry, omitted)))
}

pub(super) fn entry_is_observed(entry: &StorageEntry) -> bool {
    entry.breakdown.library == entry.path && entry.breakdown.free_space_bytes.is_some()
}

pub(super) fn volume_caption(label: &str, entry: &StorageEntry) -> String {
    if !entry_is_observed(entry) {
        return format!("{label} · {}", t!("Drive unavailable"));
    }
    let free = entry.breakdown.free_space_bytes.map(ui::bytes).unwrap_or_default();
    let total = (entry.mount_summary.total_bytes > 0)
        .then(|| ui::bytes(entry.mount_summary.total_bytes));
    let free = t!("{free} free", free = free);
    total.map_or_else(|| format!("{label} · {free}"), |total| format!("{label} · {free} / {total}"))
}

const USAGE_COLORS: [egui::Color32; 6] = [
    egui::Color32::from_rgb(0x1a, 0x9f, 0xff),
    egui::Color32::from_rgb(0xae, 0x6c, 0xc5),
    egui::Color32::from_rgb(0x5b, 0x4c, 0xaa),
    egui::Color32::from_rgb(0x3b, 0x8b, 0x61),
    egui::Color32::from_rgb(0xff, 0xc9, 0x2f),
    egui::Color32::from_rgb(0x3e, 0x46, 0x51),
];

fn usage_labels() -> [&'static str; 6] {
    [t!("Games"), t!("Shader cache"), t!("Compatdata"), t!("Workshop"),
        t!("Other"), t!("Free space")]
}

fn volume_segments(values: [Option<u64>; 6], total: u64) -> Vec<(f32, egui::Color32)> {
    let sum = values.into_iter().flatten().try_fold(0, u64::checked_add);
    if total == 0 || sum.is_none_or(|sum| sum > total) {
        // No renormalization to a guessed denominator or arbitrary full bar.
        return Vec::new();
    }
    // Use the actual volume total; missing categories are undrawn, not zero.
    values.into_iter().zip(USAGE_COLORS).filter_map(|(bytes, tint)| {
        Some(((bytes? as f64 / total as f64) as f32, tint))
    }).collect()
}

pub(super) fn append_observed_rows(
    out: &mut Vec<super::Row>, ctx: &egui::Context, selected: &ReadOnlyLibrarySelection,
    snapshot: VolumeSnapshot<'_>,
    copy_row: fn(&StorageCopyRow) -> super::Act,
) -> bool {
    use super::{Row, choice, menu_step};
    use storage_top_apps::RootOrder;

    let path = selected.root();
    let Some(entry) = (match &snapshot {
        VolumeSnapshot::Ready { receipt, entries } => selected.resolve(Some(*receipt), entries, |e| e.path.as_path()).ok(),
        _ => None,
    }).filter(|entry| entry_is_observed(entry)) else {
        out.push(Row::Info { label: path.display().to_string(), value: t!("Drive unavailable").into() });
        return false;
    };
    let Ok((view, usage)) = observed_detail(selected, snapshot, |_| String::new()) else {
        return false;
    };
    let description = usage_labels().into_iter().zip(usage.observed).map(|(label, size)| {
        let size = size.map(ui::bytes).unwrap_or_else(|| t!("Unknown").into());
        format!("{label} {size}")
    }).collect::<Vec<_>>().join(" · ");
    out.push(Row::StorageBar {
        label: view.library, detail: description,
        segments: volume_segments(usage.observed, entry.mount_summary.total_bytes),
    });

    let key = sort_id(path).with(("root-order", selected.volume().map(|k| &k.mount)));
    let order = ctx.data(|d| d.get_temp::<RootOrder>(key)).unwrap_or_default();
    let count = view.games.len();
    let title = format!("{} {count}", t!("Items"));
    if count > 1 {
        out.push(choice(entry_key(path) + "-sort", t!("Sort"), &title, order.label().into(),
            order.index() == 0, order.index() + 1 == RootOrder::ALL.len(),
            menu_step(RootOrder::ALL.map(RootOrder::label), Some(order.index()), move |_, _, ctx, change| {
                let index = change.index(RootOrder::ALL.len(), order.index());
                ctx.data_mut(|d| d.insert_temp(key, RootOrder::ALL[index]));
                ctx.request_repaint();
            })));
    } else {
        let value = if count > 0 { String::new() }
            else if usage.omitted_copies > 0 { t!("Duplicate or unknown entries").into() }
            else { t!("None found").into() };
        out.push(Row::Info { label: title, value });
    }
    let mut games = view.games;
    storage_top_apps::sort_volume_games(&mut games, order);
    for game in games {
        let Some(copy) = storage_top_apps::unambiguous_copy(entry, game.app_id) else { continue };
        let target = StorageCopyRow {
            volume: selected.clone(), app_id: copy.app_id, install_dir: copy.install_dir.clone(),
        };
        out.push(Row::Button {
            key: target.row_key(), icon: icons::DRIVES,
            label: format!("{} · {}", game.name, ui::bytes(game.bytes)),
            danger: false, checked: false,
            act: copy_row(&target),
        });
    }
    true
}

fn storage_issue_label(issue: VolumeIssue) -> &'static str {
    match issue {
        VolumeIssue::Scanning => t!("Scanning…"),
        VolumeIssue::Expired => t!("Storage changed"),
        VolumeIssue::Unavailable => t!("Unavailable"),
        VolumeIssue::RootMissing => t!("Drive unavailable"),
        VolumeIssue::Duplicate => t!("Duplicate library entries"),
    }
}

#[cfg(test)]
pub(super) fn observed_view_for_test(
    selected: &ReadOnlyLibrarySelection, snapshot: VolumeSnapshot<'_>,
    summarize: impl FnOnce(&StorageEntry) -> String,
) -> Option<DetailView> {
    let (mut view, _) = observed_detail(selected, snapshot, summarize).ok()?;
    view.games.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.app_id.cmp(&b.app_id)));
    Some(view)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_observed(
    ui: &Ui, focus: &mut Focus, clip: Rect, origin: f32, s: f32, active: bool,
    selected: &ReadOnlyLibrarySelection, snapshot: VolumeSnapshot<'_>,
    copy: Option<&StorageCopyRow>, can_manage: bool, media: &[StorageMediaRow], summarize: impl FnOnce(&StorageEntry) -> String,
) -> BodyResult {
    let copy_valid = copy.is_none_or(|copy| match &snapshot {
        VolumeSnapshot::Ready { receipt, entries } => selected.resolve(Some(*receipt), entries, |row| row.path.as_path()).ok()
            .and_then(|entry| storage_top_apps::unambiguous_copy(entry, copy.app_id))
            .is_some_and(|observed| observed.install_dir == copy.install_dir),
        _ => false,
    });
    match observed_detail(selected, snapshot, summarize) {
        Ok((mut view, use_)) if copy_valid => {
            if let Some(copy) = copy { view.games.retain(|game| game.app_id == copy.app_id); }
            draw_detail(ui, focus, clip, origin, s, active, selected.root(), Some(&view),
                Some(use_), None, copy.filter(|_| can_manage),
                if copy.is_none() { Some((selected, media)) } else { None })
        }
        Err(issue) => draw_detail(ui, focus, clip, origin, s, active, selected.root(), None, None, Some(issue), None, None),
        _ => draw_detail(ui, focus, clip, origin, s, active, selected.root(), None, None, Some(VolumeIssue::Unavailable), None, None),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DetailOrder {
    #[default]
    Largest,
    Smallest,
}

impl DetailOrder {
    fn next(self) -> Self {
        match self { Self::Largest => Self::Smallest, Self::Smallest => Self::Largest }
    }

    fn label(self) -> &'static str {
        match self { Self::Largest => t!("Largest first"), Self::Smallest => t!("Smallest first") }
    }
}

/// Sort only the rendered index projection. Do not alter the received cache,
/// conflate multiple libraries, or use the mutable display ordinal as focus ID.
fn ordered_games(games: &[GameLine], order: DetailOrder) -> Vec<usize> {
    let mut indices = (0..games.len()).collect::<Vec<_>>();
    indices.sort_by(|&a, &b| {
        let size = match order {
            DetailOrder::Largest => games[b].bytes.cmp(&games[a].bytes),
            DetailOrder::Smallest => games[a].bytes.cmp(&games[b].bytes),
        };
        size.then(games[a].app_id.cmp(&games[b].app_id)).then(a.cmp(&b))
    });
    indices
}

fn sort_id(root: &Path) -> Id {
    Id::unique(("bp-storage-details-sort", entry_key(root)))
}

fn game_focus_id(root: &Path, game: &GameLine, source_index: usize) -> Id {
    Id::unique(("bp-storage-details-game", entry_key(root), game.app_id, source_index))
}

fn remembered_order(ui: &Ui, id: Id, frame: u64) -> DetailOrder {
    ui.ctx().data(|data| data.get_temp::<(u64, DetailOrder)>(id))
        .filter(|&(last, _)| last == frame || last.checked_add(1) == Some(frame))
        .map_or(DetailOrder::Largest, |(_, order)| order)
}

/// Presentation only; never use this label as a selection key.
fn compact_library_label(path: &Path, full: &str, fits: bool) -> String {
    if fits { return full.to_owned(); }
    let volume = path.strip_prefix("/run/media").ok()
        .and_then(|rest| rest.iter().nth(1))
        .or_else(|| path.file_name())
        .and_then(|part| part.to_str())
        .filter(|name| !name.is_empty() && *name != full);
    volume.map_or_else(|| full.to_owned(), |name| format!("{name} ({full})"))
}

// Keep storage's intentional two-line header cap in sync with paint::wrapped.
// Network readouts now use uncapped, independently scaled galleys; borrowing
// their geometry would change this header and every subsequent hit rectangle.
fn wrapped_header_height(p: &egui::Painter, text: &str, font: egui::FontId, width: f32) -> f32 {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, egui::Color32::WHITE, width.max(1.0));
    job.wrap.max_rows = 2;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job).size().y.ceil()
}

/// Rows expose the existing received inventory only. The sorting action is
/// presentation-local and never dispatches a storage, mount or app mutation.
/// The only host transition returned by this read-only child remains Back.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw(
    ui: &Ui, focus: &mut Focus, clip: Rect, origin: f32, s: f32,
    active: bool, requested_root: &Path, view: Option<&DetailView>,
) -> BodyResult {
    draw_detail(ui, focus, clip, origin, s, active, requested_root, view, None, None, None, None)
}

#[allow(clippy::too_many_arguments)]
fn draw_detail(
    ui: &Ui, focus: &mut Focus, clip: Rect, origin: f32, s: f32,
    active: bool, requested_root: &Path, view: Option<&DetailView>,
    usage: Option<VolumeUsage>, issue: Option<VolumeIssue>, management: Option<&StorageCopyRow>,
    media: Option<(&ReadOnlyLibrarySelection, &[StorageMediaRow])>,
) -> BodyResult {
    let span = clip.x_range();
    let clip = clip.intersect(ui.clip_rect());
    let painter = ui.painter().with_clip_rect(clip);
    let active = active && ui.is_enabled();
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    let hit_clip = if active { clip } else { Rect::NOTHING };
    let mut y = origin;
    let mut manage = false;
    let mut media_action = None;
    let row = |top, height| super::settings_detail_row(span, top, height, s);
    let crumb = row(y, 52.0);
    let hit = primitives::sp_row_action(
        ui, focus, back_id(), crumb, hit_clip, t!("Storage"), None, Some(icons::CARET_LEFT), false, s,
    );
    y = crumb.bottom();
    let width = (span.max - span.min - 28.0 * s).max(1.0);
    let path = view.map_or_else(|| requested_root.display().to_string(), |v| v.library.clone());
    let font = w::font_bold(SpTypography::FIELD_LABEL * s);
    let path = compact_library_label(requested_root, &path,
        paint::text_width(&painter, &path, font.clone()) <= width);
    let path_h = wrapped_header_height(&painter, &path, font.clone(), width);
    let meta = w::font(SpTypography::ACTIVITY_META * s);
    let meta_h = view.map_or(0.0, |v| wrapped_header_height(&painter, &v.summary, meta.clone(), width));
    let header = row(y, 70.0_f32.max((path_h + meta_h) / s + 26.0));
    y = header.bottom();
    let left = header.left() + 14.0 * s;
    paint::wrapped(&painter, pos2(left, header.top() + 10.0 * s), &path, font,
        SpPalette::HIGH_EMPHASIS, width, 2);
    if let Some(view) = view {
        paint::wrapped(&painter, pos2(left, header.top() + 16.0 * s + path_h), &view.summary,
            meta, SpPalette::FIELD_LABEL, width, 2);
        if let Some(usage) = usage {
            for (label, bytes) in usage_labels().into_iter().zip(usage.observed) {
                let rect = row(y, 43.0);
                let value = bytes.map(|n| ui::bytes(n).to_string())
                    .unwrap_or_else(|| t!("Unknown").to_owned());
                primitives::sp_row_info(&painter, rect, label, &value, s);
                y = rect.bottom();
            }
            if usage.omitted_copies > 0 {
                let rect = row(y, 43.0);
                let value = usage.omitted_copies.to_string();
                primitives::sp_row_info(&painter, rect, t!("Duplicate or unknown entries"), &value, s);
                y = rect.bottom();
            }
        }
        if let Some((selected, rows)) = media {
            for item in rows {
                let rect = row(y, 48.0);
                let value = item.value();
                if item.enabled {
                    let complete = active && clip.contains_rect(rect);
                    let action = primitives::sp_row_action(ui, focus, item.action.detail_id(selected),
                        rect, if complete { clip } else { Rect::NOTHING }, item.action.label(),
                        if value.is_empty() { None } else { Some(value.as_str()) },
                        Some(icons::CARET_RIGHT), false, s);
                    if complete && action.activated && !hit.activated && media_action.is_none() {
                        media_action = Some(item.action);
                    }
                } else {
                    primitives::sp_row_info(&painter, rect, item.action.label(), &value, s);
                }
                y = rect.bottom();
            }
        }
        if let Some(copy) = management {
            let rect = row(y, 52.0);
            let complete = active && clip.contains_rect(rect);
            let review = primitives::sp_row_action(ui, focus, copy.row_id().with("review"),
                rect, if complete { clip } else { Rect::NOTHING }, t!("Manage"),
                None, Some(icons::CARET_RIGHT), false, s);
            manage = complete && review.activated && !hit.activated;
            y = rect.bottom();
        }
        let list_header = row(y, 48.0);
        y = list_header.bottom();
        let sort = sort_id(requested_root);
        let state = sort.with("order");
        let frame = ui.ctx().cumulative_frame_nr();
        let mut order = remembered_order(ui, state, frame);
        let count = format!("{} {} · {}", t!("Items"), view.games.len(), t!("Read-only"));
        if view.games.len() > 1 {
            let w = (list_header.width() * 0.46).max(1.0);
            let action_rect = Rect::from_min_max(
                pos2(list_header.right() - w, list_header.top()), list_header.max,
            );
            let count_rect = Rect::from_min_max(list_header.min, pos2(action_rect.left(), list_header.bottom()));
            primitives::sp_row_info(&painter, count_rect, &count, "", s);
            let order_hit = primitives::sp_row_action(ui, focus, sort, action_rect, hit_clip,
                t!("Sort by size"), None, Some(order.label()), false, s);
            if active && !hit.activated && order_hit.activated {
                order = order.next();
                ui.ctx().request_repaint();
            }
        } else {
            primitives::sp_row_info(&painter, list_header, &count, "", s);
        }
        if active && hit.activated {
            ui.ctx().data_mut(|data| { data.remove::<(u64, DetailOrder)>(state); });
        } else {
            ui.ctx().data_mut(|data| data.insert_temp(state, (frame, order)));
        }
        if view.games.is_empty() {
            let rect = row(y, 56.0);
            primitives::sp_row_info(&painter, rect, t!("Installed games"), t!("None found"), s);
            y = rect.bottom();
        }
        for source_index in ordered_games(&view.games, order) {
            let game = &view.games[source_index];
            let rect = row(y, 58.0);
            y = rect.bottom();
            // Read-only keyboard/DPAD inspection stops for scrolling, not
            // clickable pseudo-buttons; the parent retains Manage actions.
            let id = game_focus_id(requested_root, game, source_index);
            let info = focus.item(ui, id, rect, Rect::NOTHING, Place::Page);
            if !rect.intersect(clip).is_positive() {
                continue;
            }
            if info.focused {
                focus.hide_ring();
                painter.rect_filled(rect, primitives::corner_radius(4.0 * s), SpPalette::GREYNEUTRAL_8);
            }
            primitives::sp_row_info(&painter, rect, &game.name, &ui::bytes(game.bytes), s);
        }
    } else {
        let rect = row(y, 60.0);
        let state = sort_id(requested_root).with("order");
        if active { ui.ctx().data_mut(|data| { data.remove::<(u64, DetailOrder)>(state); }); }
        let reason = issue.map_or(t!("Unavailable"), storage_issue_label);
        primitives::sp_row_info(&painter, rect, t!("Library details"), reason, s);
        y = rect.bottom();
    }
    BodyResult { next_y: y, back: active && hit.activated, manage, media: media_action }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct GameCopy {
        app_id: u32,
        host_library: PathBuf,
        bytes: u64,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Library {
        display: &'static str,
        path: PathBuf,
        copies: Vec<GameCopy>,
    }

    fn root(lib: &Library) -> &Path {
        lib.path.as_path()
    }

    #[test]
    fn w34_storage_media_unknown_duplicate_and_empty_are_distinct() {
        use StorageMediaAction::*;
        let quantities = [(Screenshots, 0, 0), (Recordings, 2, 42),
            (Background, 1, 3), (Background, 1, 3)];
        let empty = storage_media_row(Screenshots, &quantities, true, "Unknown");
        assert!(empty.enabled);
        assert_eq!(empty.measured, Some((0, 0)));
        assert_eq!(storage_media_row(Recordings, &quantities, true, "Unknown").measured, Some((2, 42)));
        let duplicate = storage_media_row(Background, &quantities, true, "Unknown");
        assert!(!duplicate.enabled);
        assert_eq!(duplicate.measured, None);
        assert_eq!(duplicate.value(), "Unknown");
        let stale = storage_media_row(Screenshots, &quantities, false, "Unknown");
        assert!(!stale.enabled);
        assert_eq!(stale.measured, None);
        assert!(storage_media_row(RecordingSettings, &[], true, "").enabled);
        assert_ne!(Screenshots.root_id(&ReadOnlyLibrarySelection::from_visible_row(Instant::now(), Path::new("/a"))),
            Recordings.root_id(&ReadOnlyLibrarySelection::from_visible_row(Instant::now(), Path::new("/a"))));
    }

    #[test]
    fn ui_w06_c06_order_keeps_cache_and_focus_identity_with_equal_sizes() {
        let games = vec![
            GameLine { app_id: 7, name: "long".into(), bytes: 20 },
            GameLine { app_id: 4, name: "same size".into(), bytes: 20 },
            GameLine { app_id: 9, name: "small".into(), bytes: 5 },
        ];
        let baseline = games.clone();
        assert_eq!(ordered_games(&games, DetailOrder::Largest), vec![1, 0, 2]);
        assert_eq!(ordered_games(&games, DetailOrder::Smallest), vec![2, 1, 0]);
        assert_eq!(games, baseline);
        let root = Path::new("/fixture/library");
        let id = game_focus_id(root, &games[0], 0);
        assert_eq!(id, game_focus_id(root, &games[0], ordered_games(&games, DetailOrder::Smallest)[2]));
        assert_ne!(id, game_focus_id(Path::new("/fixture/other"), &games[0], 0));
    }

    #[test]
    fn ui_w06_c06_sort_activation_and_passive_render_are_read_only() {
        let ctx = egui::Context::default();
        let root = Path::new("/fixture/library");
        let view = DetailView {
            library: root.display().to_string(),
            summary: "fixture bytes".to_owned(),
            games: vec![
                GameLine { app_id: 2, name: "big".into(), bytes: 20 },
                GameLine { app_id: 3, name: "smaller".into(), bytes: 5 },
            ],
        };
        let baseline = view.games.clone();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let mut last_frame = None;
        for (index, (enabled, expected)) in [
            (true, DetailOrder::Smallest),
            (false, DetailOrder::Smallest),
            (true, DetailOrder::Largest),
        ].into_iter().enumerate() {
            let mut press = true;
            let mut frame = 0;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                time: Some(index as f64 / 60.0),
                focused: true,
                ..Default::default()
            }, |root_ui| {
                let ui = &*root_ui;
                focus.current = Some(sort_id(root));
                focus.begin(ui, None, std::mem::take(&mut press));
                let clip = ui.max_rect();
                let result = draw(ui, &mut focus, clip, clip.top(), 1.0, enabled, root, Some(&view));
                assert!(!result.back);
                frame = ui.ctx().cumulative_frame_nr();
                assert_eq!(remembered_order(ui, sort_id(root).with("order"), frame), expected);
            });
            // Headless: the frame output has no renderer to consume texture changes.
            out.textures_delta.clear();
            assert!(!press, "the root UI ran this frame");
            if let Some(last) = last_frame {
                assert_eq!(frame, last + 1, "each sort observation is a fresh frame");
            }
            last_frame = Some(frame);
        }
        assert_eq!(view.games, baseline);
    }

    #[test]
    fn w34_storage_wrapped_header_keeps_painted_height_and_focused_row_aligned() {
        let root = Path::new("/fixture/library");
        let long = "Synthetic storage library with a long label ".repeat(8);
        let summary = "Synthetic capacity and available space summary ".repeat(8);
        let view = DetailView {
            library: long,
            summary,
            games: vec![GameLine { app_id: 2, name: "fixture game".into(), bytes: 20 }],
        };
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 1000.0));
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            focus.current = Some(game_focus_id(root, &view.games[0], 0));
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                let clip = Rect::from_min_size(ui.max_rect().min, egui::vec2(260.0 * s, 600.0 * s));
                let p = ui.painter().with_clip_rect(clip);
                let width = (clip.width() - 28.0 * s).max(1.0);
                let title_font = w::font_bold(SpTypography::FIELD_LABEL * s);
                let meta_font = w::font(SpTypography::ACTIVITY_META * s);
                let title = compact_library_label(root, &view.library,
                    paint::text_width(&p, &view.library, title_font.clone()) <= width);
                // Measure the actual existing capped text painter, not a guessed
                // number of lines or a new network readout convention.
                let title_paint = paint::wrapped(&p, clip.min, &title, title_font.clone(),
                    SpPalette::HIGH_EMPHASIS, width, 2);
                let meta_paint = paint::wrapped(&p, clip.min, &view.summary, meta_font.clone(),
                    SpPalette::FIELD_LABEL, width, 2);
                let title_h = wrapped_header_height(&p, &title, title_font.clone(), width);
                let meta_h = wrapped_header_height(&p, &view.summary, meta_font.clone(), width);
                assert_eq!(title_h, title_paint.height().ceil());
                assert_eq!(meta_h, meta_paint.height().ceil());
                assert!(title_h > p.layout_no_wrap("short".into(), title_font, SpPalette::HIGH_EMPHASIS).size().y);
                assert!(meta_h > p.layout_no_wrap("short".into(), meta_font, SpPalette::FIELD_LABEL).size().y);
                let header_height = paint::row_height(70.0_f32.max((title_h + meta_h) / s + 26.0), s);
                let expected_top = clip.top() + paint::row_height(52.0, s) + header_height
                    + paint::row_height(48.0, s);
                focus.begin(ui, None, false);
                let result = draw(ui, &mut focus, clip, clip.top(), s, true, root, Some(&view));
                let (bounds, place) = focus.focused().expect("actual game inspection row");
                assert_eq!(place, Place::Page);
                assert_eq!(bounds.x_range(), clip.x_range());
                assert!((bounds.top() - expected_top).abs() < 0.01);
                assert!((result.next_y - bounds.bottom()).abs() < 0.01);
                assert!(clip.contains_rect(bounds));
                assert!(focus.exists(back_id()));
                assert!(!result.back && !result.manage && result.media.is_none());
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn w27b_compact_volume_keeps_mount_identity_before_any_ellipsis() {
        let path = Path::new("/run/media/armada/EG8Y7/SteamLibrary");
        let full = path.to_str().unwrap();
        assert_eq!(compact_library_label(path, full, true), full);
        assert_eq!(compact_library_label(path, full, false), format!("EG8Y7 ({full})"));
        assert_eq!(compact_library_label(Path::new("/"), "/", false), "/");
        assert!(compact_library_label(Path::new("/home/本地库"), "/home/本地库", false).starts_with("本地库 ("));
    }

    fn fixture() -> [Library; 2] {
        let library = |path: &str, unique_id: u32, copy_bytes: u64| {
            let path = PathBuf::from(path);
            Library {
                display: "Steam Library", // deliberately identical translated text
                copies: vec![
                    GameCopy {
                        app_id: 42,
                        host_library: path.clone(),
                        bytes: copy_bytes,
                    },
                    GameCopy {
                        app_id: unique_id,
                        host_library: path.clone(),
                        bytes: 5,
                    },
                ],
                path,
            }
        };
        [
            library("/synthetic/internal/Steam", 100, 10),
            library("/synthetic/sd/Steam", 200, 30),
        ]
    }

    #[test]
    fn m5_storage_details_selects_the_second_library_by_identity_before_and_after_visual_reorder() {
        let receipt = Instant::now();
        let [internal, removable] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&removable));
        for rows in [
            [internal.clone(), removable.clone()],
            [removable.clone(), internal.clone()],
        ] {
            let resolve = selected.resolve(Some(receipt), &rows, root).unwrap();
            assert_eq!(resolve, &removable);
            assert_eq!(
                resolve
                    .copies
                    .iter()
                    .map(|g| (g.app_id, g.bytes))
                    .collect::<Vec<_>>(),
                [(42, 30), (200, 5)]
            );
            assert!(
                resolve
                    .copies
                    .iter()
                    .all(|g| g.host_library == removable.path)
            );
        }
    }

    #[test]
    fn m5_storage_details_never_retargets_removed_replaced_pending_or_ambiguous_roots() {
        let receipt = Instant::now();
        let [internal, removable] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&removable));
        assert_eq!(
            selected.resolve(Some(receipt), std::slice::from_ref(&internal), root),
            Err(Unavailable::RootMissing)
        );
        assert_eq!(
            selected.resolve(None, std::slice::from_ref(&removable), root),
            Err(Unavailable::NoUsableSnapshot)
        );
        assert_eq!(
            selected.resolve(
                Some(receipt + Duration::from_secs(1)),
                std::slice::from_ref(&removable),
                root
            ),
            Err(Unavailable::SnapshotChanged)
        );
        assert_eq!(
            selected.resolve(Some(receipt), &[removable.clone(), removable.clone()], root),
            Err(Unavailable::DuplicateRoot)
        );
    }

    #[test]
    fn w13_segments_respect_actual_denominator_and_do_not_guess_unknown_space() {
        let v = [Some(10), Some(4), None, Some(1), None, Some(20)];
        let segments = volume_segments(v, 100);
        assert_eq!(segments.len(), 4);
        assert_eq!(segments[0], (0.1, USAGE_COLORS[0]));
        assert_eq!(segments[3], (0.2, USAGE_COLORS[5]));
        assert!((segments.iter().map(|(fraction, _)| fraction).sum::<f32>() - 0.35).abs() < 1e-5);
        assert!(volume_segments(v, 20).is_empty());
        assert!(volume_segments(v, 0).is_empty());
    }

    #[test]
    fn w11_volume_receipt_binds_all_six_observations_to_the_selected_root() {
        let root = PathBuf::from("/fixture/library/a");
        let mut entry = StorageEntry {
            path: root.clone(),
            free_bytes: Some(50),
            summary: Default::default(),
            breakdown: local::storage_breakdown::LibraryStorageBreakdown {
                library: root.clone(), games_bytes: 10, soundtracks_bytes: 2, shader_cache_bytes: 3,
                compat_prefixes_bytes: 4, workshop_bytes: 1, free_space_bytes: Some(50),
            },
            per_game: Default::default(), cached_copies: vec![], orphaned: Default::default(),
            mount_summary: Default::default(),
            verified_removable_mount: None,
        };
        entry.mount_summary.total_bytes = 90;
        let receipt = Instant::now();
        let selection = ReadOnlyLibrarySelection::from_visible_row(receipt, &root);
        let render = |snapshot| observed_detail(&selection, snapshot, |_| "fixture".into())
            .map(|(view, usage)| (view.library, usage.observed));
        let mut wrong = entry.clone();
        wrong.path = PathBuf::from("/fixture/library/wrong");
        let entries = [wrong, entry.clone()];
        assert_eq!(render(VolumeSnapshot::Ready { receipt, entries: &entries }),
            Ok((root.display().to_string(), [Some(10), Some(3), Some(4), Some(1), Some(22), Some(50)])));
        assert_eq!(render(VolumeSnapshot::Scanning), Err(VolumeIssue::Scanning));
        assert_eq!(render(VolumeSnapshot::Ready { receipt: receipt + Duration::from_secs(1), entries: &entries }),
            Err(VolumeIssue::Expired));
        let duplicate = [entry.clone(), entry.clone()];
        assert_eq!(render(VolumeSnapshot::Ready { receipt, entries: &duplicate }), Err(VolumeIssue::Duplicate));
        let mut fallback = entry;
        fallback.mount_summary.total_bytes = fallback.breakdown.total_accounted_bytes();
        assert_eq!(VolumeUsage::from_entry(&fallback, 0).observed[4], None);
        fallback.breakdown.free_space_bytes = None; // host free fallback must not act as evidence
        assert_eq!(VolumeUsage::from_entry(&fallback, 0).observed, [None; 6]);
    }

    #[test]
    fn wave32_detail_rejects_ambiguous_parent_segments_even_with_matching_receipt() {
        let receipt = Instant::now();
        let mut rows = fixture();
        rows[0].path = PathBuf::from("card/../other");
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&rows[0]));
        assert_eq!(selected.resolve(Some(receipt), &rows, root), Err(Unavailable::RootMissing));
    }

    #[test]
    fn m5_storage_details_no_special_case_needed_for_one_real_library() {
        let receipt = Instant::now();
        let [internal, _] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&internal));
        assert_eq!(
            selected.resolve(Some(receipt), std::slice::from_ref(&internal), root),
            Ok(&internal)
        );
    }

    #[test]
    #[ignore = "negative: match the old 1fa fixed drive_index=0 against the second row"]
    fn historical_fixed_zero_does_not_select_the_requested_second_library() {
        let rows = fixture();
        let clicked_root = root(&rows[1]);
        // 1fa explicitly pairs its single open row with drive_index: 0.
        let old_route_index = 0;
        assert_eq!(root(&rows[old_route_index]), clicked_root);
    }
}
