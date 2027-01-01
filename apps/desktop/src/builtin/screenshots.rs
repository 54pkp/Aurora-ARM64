//! Desktop Screenshots Manager (`View -> Screenshots`).
//!
//! Show the selected account or, on explicit request, unassigned local
//! screenshots. Neither source implies permission to delete shared files.

use egui::{Align, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, TextureHandle, TextureOptions, Ui, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use local::media_manager::{
    MediaFilter, MediaKind, ShareMediaAction, ShareMediaOutcome,
};
use model::AppId;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use ui::{icons, widgets as w};

// Owned screenshot crop-copy backend wired into the desktop lightbox viewer.
// The service binds to the exact successfully decoded viewer lease, not a bare path.
pub(crate) mod crop;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CropEdge {
    Left,
    Top,
    Right,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CropSurface {
    canvas: Rect,
    hit: Rect,
    pixels_per_point: f32,
    layer: egui::LayerId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CropPointer {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CropDrag {
    surface: CropSurface,
    pointer: CropPointer,
    start: egui::Pos2,
    before: crop::CropRect,
}

const CROP_DRAG_MIN_POINTS: f32 = 4.0;

enum CropUi {
    Editing {
        draft: crop::CropDraft,
        source_tex: TextureHandle,
        preview_tex: TextureHandle,
        preview_rect: crop::CropRect,
        rect: crop::CropRect,
        drag: Option<CropDrag>,
        drag_drained: bool,
        painted_surface: Option<CropSurface>,
    },
    Reviewing {
        review: crop::CropReview,
        preview_tex: TextureHandle,
        shown_frame: Option<u64>,
    },
}

fn rgba_to_color_image(rgba: &image::RgbaImage) -> egui::ColorImage {
    let size = [rgba.width() as usize, rgba.height() as usize];
    egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
}

fn crop_error_message(err: crop::CropError) -> &'static str {
    match err {
        crop::CropError::Unavailable => t!("Crop copy is temporarily unavailable."),
        crop::CropError::Stale => t!("The selected screenshot changed. Reopen it to crop."),
        crop::CropError::InvalidSelection => t!("Select at least one pixel."),
        crop::CropError::TooLarge => t!("This screenshot is too large to crop."),
        crop::CropError::Cancelled => t!("Crop copy cancelled."),
        crop::CropError::ReadFailed | crop::CropError::DecodeFailed => {
            t!("This screenshot file is missing or unreadable.")
        }
        crop::CropError::PermissionDenied => t!("Permission denied"),
        crop::CropError::StorageFull => t!("Not enough disk space"),
        crop::CropError::EncodeFailed
        | crop::CropError::WriteFailed
        | crop::CropError::NameCollision => t!("Couldn't save a cropped copy."),
        crop::CropError::PublicationUnconfirmed => {
            t!("A copy may exist. Check the gallery before trying again.")
        }
    }
}

// A review's independent-frame proof must originate in an actual visible
// preview, not the modal's invisible sizing or a discarded paint pass.
fn observe_crop_review_presentation(shown: &mut Option<u64>, frame: u64, painted: bool, discard: bool) {
    if discard { return; }
    if !painted { *shown = None; }
    else if shown.is_none() { *shown = Some(frame); }
}

fn full_crop_rect((width, height): (u32, u32)) -> crop::CropRect {
    crop::CropRect { x: 0, y: 0, width, height }
}

fn crop_rect_valid_for((width, height): (u32, u32), rect: crop::CropRect) -> bool {
    rect.width > 0
        && rect.height > 0
        && rect.x.checked_add(rect.width).is_some_and(|right| right <= width)
        && rect.y.checked_add(rect.height).is_some_and(|bottom| bottom <= height)
}

fn fit_crop_canvas(area: Rect, (w, h): (u32, u32)) -> Option<Rect> {
    if !area.is_finite() || !area.is_positive() || w == 0 || h == 0 {
        return None;
    }
    let size = vec2(w as f32, h as f32);
    let scale = (area.width() / size.x).min(area.height() / size.y);
    let canvas = Rect::from_center_size(area.center(), size * scale).intersect(area);
    (canvas.is_finite() && canvas.is_positive()).then_some(canvas)
}

fn crop_screen_point(pixel: u32, min: f32, max: f32, count: u32) -> f32 {
    let min = f64::from(min);
    (min + (f64::from(max) - min) * f64::from(pixel) / f64::from(count)) as f32
}

fn crop_axis_points(a: f32, b: f32, min: f32, max: f32, count: u32) -> (u32, u32) {
    let to_pixel = |point: f32| {
        let min64 = f64::from(min);
        let p = ((f64::from(point) - min64) / (f64::from(max) - min64)).clamp(0.0, 1.0)
            * f64::from(count);
        let nearest = p.round();
        if point == crop_screen_point(nearest as u32, min, max, count) { nearest } else { p }
    };
    let first = (to_pixel(a.min(b)).floor() as u32).min(count - 1);
    let last = to_pixel(a.max(b)).ceil() as u32;
    (first, last.clamp(first + 1, count))
}

fn crop_rect_from_drag(
    size: (u32, u32),
    canvas: Rect,
    start: egui::Pos2,
    end: egui::Pos2,
) -> Option<crop::CropRect> {
    if size.0 == 0
        || size.1 == 0
        || !canvas.is_finite()
        || !canvas.is_positive()
        || !start.x.is_finite()
        || !start.y.is_finite()
        || !end.x.is_finite()
        || !end.y.is_finite()
        || !canvas.contains(start)
    {
        return None;
    }
    let (x, right) = crop_axis_points(start.x, end.x, canvas.left(), canvas.right(), size.0);
    let (y, bottom) = crop_axis_points(start.y, end.y, canvas.top(), canvas.bottom(), size.1);
    Some(crop::CropRect { x, y, width: right - x, height: bottom - y })
}

fn crop_screen_rect(size: (u32, u32), rect: crop::CropRect, canvas: Rect) -> Rect {
    let x = |p| crop_screen_point(p, canvas.left(), canvas.right(), size.0);
    let y = |p| crop_screen_point(p, canvas.top(), canvas.bottom(), size.1);
    Rect::from_min_max(
        egui::pos2(x(rect.x), y(rect.y)),
        egui::pos2(x(rect.x + rect.width), y(rect.y + rect.height)),
    )
}

fn nudge_crop_rect(
    size: (u32, u32),
    rect: crop::CropRect,
    edge: CropEdge,
    step: i32,
) -> crop::CropRect {
    if size.0 == 0 || size.1 == 0 {
        return rect;
    }
    let (mut l, mut t, mut r, mut b) = (
        rect.x,
        rect.y,
        rect.x.saturating_add(rect.width).min(size.0),
        rect.y.saturating_add(rect.height).min(size.1),
    );
    match edge {
        CropEdge::Left => l = l.saturating_add_signed(step).min(r.saturating_sub(1)),
        CropEdge::Top => t = t.saturating_add_signed(step).min(b.saturating_sub(1)),
        CropEdge::Right => r = r.saturating_add_signed(step).clamp(l.saturating_add(1), size.0),
        CropEdge::Bottom => b = b.saturating_add_signed(step).clamp(t.saturating_add(1), size.1),
    }
    crop::CropRect {
        x: l,
        y: t,
        width: r.saturating_sub(l).max(1),
        height: b.saturating_sub(t).max(1),
    }
}

fn apply_crop_drag(
    size: (u32, u32),
    rect: &mut crop::CropRect,
    drag: &mut Option<CropDrag>,
    drained: &mut bool,
    surface: Option<CropSurface>,
    events: &[egui::Event],
    primary_down: bool,
    touches_down: bool,
    zoomed: bool,
    top_layer_at: impl Fn(egui::Pos2) -> Option<egui::LayerId>,
) -> bool {
    use egui::{Event, PointerButton::Primary, TouchPhase};
    let touch_batch = touches_down || events.iter().any(|event| matches!(event, Event::Touch { .. }))
        || drag.is_some_and(|active| matches!(active.pointer, CropPointer::Touch(..)));
    // One batch can deliver an old Up before the pinch/loss that invalidates it.
    let invalidated = zoomed || events.iter().any(|event| matches!(event,
        Event::Zoom(factor) if *factor != 1.0
    ) || matches!(event, Event::WindowFocused(false))
        || (!touch_batch && matches!(event, Event::PointerGone)));
    let surface = surface.filter(|_| !invalidated);
    let owns_hit = |s: CropSurface, p: egui::Pos2| {
        s.hit.contains(p) && top_layer_at(p) == Some(s.layer)
    };
    let cancel = |drag: &mut Option<CropDrag>, drained: &mut bool, rect: &mut crop::CropRect| {
        if let Some(active) = drag.take() {
            *rect = active.before;
            *drained = true;
        }
    };
    if drag.is_some_and(|active| Some(active.surface) != surface
        || !owns_hit(active.surface, active.start)
        || (touch_batch && active.pointer == CropPointer::Mouse)
        || events.iter().any(|event| matches!(event,
            Event::Touch { device_id, id, phase, .. }
                if (*phase == TouchPhase::Cancel && active.pointer == CropPointer::Touch(*device_id, *id))
                    || (*phase == TouchPhase::Start && active.pointer != CropPointer::Touch(*device_id, *id))
        )))
    {
        cancel(drag, drained, rect);
    }
    let mut owned = invalidated || drag.is_some() || *drained;
    for event in events {
        let (source, phase, pos) = match *event {
            Event::PointerButton { pos, button: Primary, pressed, .. } if !touch_batch => (
                CropPointer::Mouse,
                if pressed { TouchPhase::Start } else { TouchPhase::End },
                pos,
            ),
            Event::PointerMoved(pos) if !touch_batch => (CropPointer::Mouse, TouchPhase::Move, pos),
            Event::Touch { device_id, id, phase, pos, .. } => (CropPointer::Touch(device_id, id), phase, pos),
            Event::PointerGone if !touch_batch => {
                cancel(drag, drained, rect);
                continue;
            }
            _ => continue,
        };
        match phase {
            TouchPhase::Start => {
                if drag.is_some() {
                    // Concurrent or repeated down cannot take over an owned gesture.
                    cancel(drag, drained, rect);
                } else if !*drained && let Some(surface) = surface
                    && owns_hit(surface, pos) && crop_rect_from_drag(size, surface.canvas, pos, pos).is_some()
                {
                    *drag = Some(CropDrag { surface, pointer: source, start: pos, before: *rect });
                    owned = true;
                }
            }
            TouchPhase::Move | TouchPhase::End => {
                if let Some(active) = *drag && active.pointer == source {
                    if !pos.x.is_finite() || !pos.y.is_finite() {
                        cancel(drag, drained, rect);
                    } else if active.start.distance(pos) < CROP_DRAG_MIN_POINTS {
                        // A tap, small jitter, or drag returned to its origin
                        // cannot replace the existing crop with a one-pixel box.
                        *rect = active.before;
                    } else if let Some(next) = crop_rect_from_drag(size, active.surface.canvas, active.start, pos) {
                        *rect = next;
                    }
                    if phase == TouchPhase::End {
                        *drag = None;
                    }
                }
            }
            TouchPhase::Cancel => {
                if drag.is_some_and(|active| active.pointer == source) {
                    cancel(drag, drained, rect);
                }
            }
        }
    }
    if !primary_down && !touches_down && (drag.is_some() || *drained) {
        cancel(drag, drained, rect);
        *drained = false;
    }
    owned
}

fn refresh_edit_preview(
    egui_ctx: &egui::Context,
    ticket: u64,
    draft: &crop::CropDraft,
    rect: crop::CropRect,
    preview_tex: &mut TextureHandle,
    preview_rect: &mut crop::CropRect,
) {
    if *preview_rect != rect {
        if let Ok(preview_rgba) = draft.preview(rect) {
            *preview_tex = egui_ctx.load_texture(
                format!("shot-crop-preview-{ticket}"),
                rgba_to_color_image(&preview_rgba),
                TextureOptions::LINEAR,
            );
            *preview_rect = rect;
        }
    }
}

const MAX_SHOT_DIM: u32 = 8192;
const MAX_SHOT_ALLOC: u64 = 64 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ShotSort {
    #[default]
    Newest,
    Oldest,
    Name,
}

// A path or a second-resolution name is not the identity of the file it
// names. On native Linux the inode and change time also distinguish a
// replacement with the same size and displayed timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ShotStamp {
    len: u64,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
}

fn shot_stamp(meta: &std::fs::Metadata) -> Option<ShotStamp> {
    if !meta.is_file() || meta.len() == 0 { return None; }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Some(ShotStamp {
        len: meta.len(), modified: meta.modified().ok()?, created: meta.created().ok(),
        #[cfg(unix)]
        inode: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
    })
}

fn same_shot(scanned: Option<ShotStamp>, observed: Option<ShotStamp>) -> bool {
    scanned.is_some() && scanned == observed
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShotEntry {
    app_id: AppId,
    name: String,
    path: PathBuf,
    modified: u64,
    stamp: Option<ShotStamp>,
    kind: MediaKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scope {
    owner: Option<model::SteamId>,
    root: PathBuf,
    shared: bool,
}

impl Scope {
    fn new(owner: Option<model::SteamId>, steam: &Path, shared: bool) -> Self {
        let owner = owner.filter(|id| model::account_id(*id) != 0);
        let shared = owner.is_some() && shared;
        let root = if shared || owner.is_none() { PathBuf::new() } else { steam.to_owned() };
        Self { owner, root, shared }
    }

    fn album(&self, config: impl FnOnce() -> PathBuf) -> Option<(PathBuf, PathBuf)> {
        if self.shared {
            let root = config();
            return root.is_absolute().then(|| (root.clone(), root.join("screenshots")));
        }
        let id = model::account_id(self.owner?);
        self.root.is_absolute().then(|| {
            let remote = self.root.join("userdata").join(id.to_string()).join("760/remote");
            (self.root.clone(), remote)
        })
    }
}

fn game_filter(arg: Option<&str>) -> Option<AppId> {
    arg.and_then(|a| a.trim().parse().ok())
}

fn gallery_filter(app_id: Option<AppId>, kind: Option<MediaKind>) -> MediaFilter {
    MediaFilter { app_id, kind, ..Default::default() }
}

fn visible(shots: &[ShotEntry], app: Option<AppId>, kind: Option<MediaKind>, path: &Path) -> bool {
    let filter = gallery_filter(app, kind);
    shots.iter().any(|s| s.path == path && filter.accepts(Some(s.app_id), s.kind, false))
}

fn backup_path_is_current(
    shots: &[ShotEntry],
    app: Option<AppId>,
    kind: Option<MediaKind>,
    path: &Path,
    observe: impl FnOnce(&Path) -> Option<ShotStamp>,
) -> bool {
    // Like preview and delete, manual backup must refer to the scanned row,
    // not a different file that has since appeared at the same pathname.
    let mut matching = shots.iter().filter(|shot| shot.path == path);
    let Some(shot) = matching.next() else { return false };
    matching.next().is_none()
        && gallery_filter(app, kind).accepts(Some(shot.app_id), shot.kind, false)
        && shot.stamp.is_some()
        && same_shot(shot.stamp, observe(path))
}

fn filter_entries(
    shots: &[ShotEntry],
    filter_app: Option<AppId>,
    filter_kind: Option<MediaKind>,
    sort: ShotSort,
) -> Vec<ShotEntry> {
    let filter = gallery_filter(filter_app, filter_kind);
    let mut out: Vec<_> = shots.iter()
        .filter(|s| filter.accepts(Some(s.app_id), s.kind, false)).cloned().collect();
    // Directory enumeration order is not stable; a refreshed gallery must not
    // move the active card just because two files share a name or timestamp.
    match sort {
        ShotSort::Newest => out.sort_by(|a, b| b.modified.cmp(&a.modified)
            .then_with(|| b.name.cmp(&a.name)).then_with(|| a.path.cmp(&b.path))),
        ShotSort::Oldest => out.sort_by(|a, b| a.modified.cmp(&b.modified)
            .then_with(|| a.name.cmp(&b.name)).then_with(|| a.path.cmp(&b.path))),
        ShotSort::Name => out.sort_by_cached_key(|s| (s.name.to_lowercase(), s.name.clone(), s.path.clone())),
    }
    out
}

fn sibling_thumbnail_path(path: &Path) -> Option<PathBuf> {
    let (dir, name) = path.parent().zip(path.file_name())?;
    Some(dir.join("thumbnails").join(name))
}

fn sibling_thumbnail_source(root: &Path, path: &Path) -> Option<ShotSource> {
    let path = sibling_thumbnail_path(path)?;
    let stamp = Screenshots::current_stamp(root, &path)?;
    Some(ShotSource { path, stamp })
}

fn remove_sibling_thumbnail(root: &Path, path: &Path, reviewed: &ShotSource) {
    // Do not remove a thumbnail newly made for a replacement screenshot.
    if sibling_thumbnail_path(path).as_ref() != Some(&reviewed.path)
        || !std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return;
    }
    let Ok(opened) = Folder::image(root, &reviewed.path) else { return };
    let observed = opened.metadata().ok().and_then(|meta| shot_stamp(&meta));
    // Like the main file, the existing scoped pathname deletion is not an
    // atomic unlink-if-stamp operation. Keep the handle through submission.
    let allowed = root.to_owned();
    let _ = submit_if_same_shot(reviewed.stamp, observed, || {
        local::media_manager::delete_media_item(std::slice::from_ref(&allowed), &reviewed.path)
    });
    drop(opened);
}

const SHOT_THUMB_WORKERS: usize = 2;
const SHOT_THUMB_CACHE: usize = 48;
// A revoked receiver does not stop a decode already in spawn_blocking. Hold a
// process-wide slot until the worker actually finishes, even across navigation.
static SHOT_THUMB_SLOTS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(SHOT_THUMB_WORKERS);
static SHOT_FULL_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShotSource {
    path: PathBuf,
    stamp: ShotStamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShotDeleteReview {
    source: ShotSource,
    name: String,
    scope: Scope,
    generation: u64,
    view_epoch: u64,
    filter_app: Option<AppId>,
    filter_kind: Option<MediaKind>,
    opened_frame: u64,
    thumbnail: Option<ShotSource>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShotDeleteOutcome {
    Deleted,
    Stale,
    Failed,
}

// This is an admission check, not a filesystem atomicity guarantee.
fn submit_if_same_shot<T>(expected: ShotStamp, observed: Option<ShotStamp>, submit: impl FnOnce() -> T) -> Option<T> {
    same_shot(Some(expected), observed).then(submit)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShotDecodeLease {
    source: ShotSource,
    generation: u64,
    request: u64,
}

type ShotImage = Result<egui::ColorImage, String>;

enum DecodeResult {
    Thumb { lease: ShotDecodeLease, image: ShotImage },
    Full { lease: ShotDecodeLease, image: ShotImage },
}

pub struct Screenshots {
    rt: tokio::runtime::Handle,
    ctx: egui::Context,
    tx: mpsc::UnboundedSender<DecodeResult>,
    rx: mpsc::UnboundedReceiver<DecodeResult>,
    shots: Vec<ShotEntry>,
    scope: Option<Scope>,
    root: PathBuf,
    unavailable: bool,
    generation: u64,
    next_request: u64,
    view_epoch: Option<u64>,
    layout_stamp: Option<(u32, u32, u32)>,
    filter_app: Option<AppId>,
    filter_kind: Option<MediaKind>,
    sort: ShotSort,
    thumbs: VecDeque<(ShotSource, Option<TextureHandle>)>,
    in_flight: HashMap<PathBuf, ShotDecodeLease>,
    viewer: Option<PathBuf>,
    viewer_pending: Option<ShotDecodeLease>,
    viewer_decoded: Option<ShotDecodeLease>,
    crop_ticket: u64,
    crop_ui: Option<CropUi>,
    viewer_tex: Option<(PathBuf, TextureHandle)>,
    viewer_err: Option<String>,
    confirm_delete: Option<ShotDeleteReview>,
}

impl Screenshots {
    pub fn new(rt: tokio::runtime::Handle, ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rt,
            ctx,
            tx,
            rx,
            shots: Vec::new(),
            scope: None,
            root: PathBuf::new(),
            unavailable: false,
            generation: 0,
            next_request: 0,
            view_epoch: None,
            layout_stamp: None,
            filter_app: None,
            filter_kind: None,
            sort: ShotSort::Newest,
            thumbs: VecDeque::new(),
            in_flight: HashMap::new(),
            viewer: None,
            viewer_pending: None,
            viewer_decoded: None,
            crop_ticket: 0,
            crop_ui: None,
            viewer_tex: None,
            viewer_err: None,
            confirm_delete: None,
        }
    }

    fn reset(&mut self) {
        // A reset is the owner/album/visit boundary, not just a change of path.
        // The receiver and generation both fence late A → B → A replies.
        self.generation = self.generation.wrapping_add(1);
        (self.tx, self.rx) = mpsc::unbounded_channel();
        self.scope = None;
        self.view_epoch = None;
        self.layout_stamp = None;
        self.root.clear();
        self.shots.clear();
        self.thumbs.clear();
        self.in_flight.clear();
        self.confirm_delete = None;
        self.close_viewer();
    }

    fn backup_path(&self, path: &Path) -> bool {
        backup_path_is_current(&self.shots, self.filter_app, self.filter_kind, path, |path| {
            Self::current_stamp(&self.root, path)
        })
    }

    fn share_copy_path(&self, path: &Path) -> Option<String> {
        if !self.backup_path(path) {
            return None;
        }
        match local::media_manager::prepare_share_media(
            std::slice::from_ref(&self.root),
            path,
            ShareMediaAction::CopyFilePath,
        ) {
            Ok(ShareMediaOutcome::CopiedFilePath(p)) => Some(p),
            _ => None,
        }
    }

    fn share_open_folder(&self, path: &Path) -> Option<PathBuf> {
        if !self.backup_path(path) {
            return None;
        }
        match local::media_manager::prepare_share_media(
            std::slice::from_ref(&self.root),
            path,
            ShareMediaAction::OpenContainingFolder,
        ) {
            Ok(ShareMediaOutcome::ContainingFolder(dir)) => Some(dir),
            _ => None,
        }
    }

    fn owned_delete_scope(&self) -> Option<&Scope> {
        self.scope.as_ref().filter(|scope| !scope.shared && scope.owner.is_some()
            && scope.root == self.root && self.view_epoch.is_some())
    }

    fn delete_source_listed(&self, source: &ShotSource) -> bool {
        if self.owned_delete_scope().is_none() { return false; }
        let mut rows = self.shots.iter().filter(|entry| entry.path == source.path);
        let Some(row) = rows.next() else { return false };
        rows.next().is_none() && row.stamp == Some(source.stamp)
            && gallery_filter(self.filter_app, self.filter_kind).accepts(Some(row.app_id), row.kind, false)
    }

    fn can_delete(&self, source: &ShotSource) -> bool {
        self.delete_source_listed(source)
            && same_shot(Some(source.stamp), Self::current_stamp(&self.root, &source.path))
    }

    fn begin_delete(&self, displayed: &ShotEntry, opened_frame: u64) -> Option<ShotDeleteReview> {
        // The clicked card/viewer must provide its scanned stamp. Never take
        // the stamp of whatever happens to be at its path when clicked.
        let source = ShotSource { path: displayed.path.clone(), stamp: displayed.stamp? };
        let scope = self.owned_delete_scope()?.clone();
        if !self.can_delete(&source) { return None; }
        Some(ShotDeleteReview {
            thumbnail: sibling_thumbnail_source(&self.root, &source.path),
            source, name: displayed.name.clone(), scope, generation: self.generation,
            view_epoch: self.view_epoch?, filter_app: self.filter_app,
            filter_kind: self.filter_kind, opened_frame,
        })
    }

    fn delete_review_current(&self, review: &ShotDeleteReview) -> bool {
        self.owned_delete_scope() == Some(&review.scope)
            && self.generation == review.generation
            && self.view_epoch == Some(review.view_epoch)
            && self.filter_app == review.filter_app && self.filter_kind == review.filter_kind
            && self.delete_source_listed(&review.source)
    }

    fn take_delete_review(&mut self, displayed: &ShotDeleteReview) -> Option<ShotDeleteReview> {
        let review = self.confirm_delete.take()?;
        (review == *displayed && self.delete_review_current(&review)).then_some(review)
    }

    fn refresh_after_delete_mismatch(&mut self) {
        let epoch = self.view_epoch;
        if let Some(scope) = self.scope.clone() {
            self.reload(scope);
            self.view_epoch = epoch;
        } else {
            self.reset();
        }
        self.ctx.request_repaint();
    }

    fn delete_confirmed(&mut self, displayed: &ShotDeleteReview) -> ShotDeleteOutcome {
        // Retire the displayed consent before performing I/O, even on error.
        let Some(review) = self.take_delete_review(displayed) else { return ShotDeleteOutcome::Stale };
        let path = review.source.path.as_path();
        let Ok(opened) = Folder::image(&self.root, path) else { return ShotDeleteOutcome::Stale };
        let observed = opened.metadata().ok().and_then(|meta| shot_stamp(&meta));
        // Re-open immediately before the existing scoped delete. This checks
        // the original stamp and keeps the file handle alive, but the backend
        // still validates/unlinks a pathname: concurrent replacement between
        // this check and unlink is not atomically excluded.
        let outcome = submit_if_same_shot(review.source.stamp, observed, || {
            local::media_manager::delete_media_item(std::slice::from_ref(&self.root), path)
        });
        drop(opened);
        match outcome {
            None => ShotDeleteOutcome::Stale,
            Some(Err(_)) => ShotDeleteOutcome::Failed,
            Some(Ok(_)) => {
                if let Some(thumbnail) = &review.thumbnail {
                    remove_sibling_thumbnail(&self.root, path, thumbnail);
                }
                self.shots.retain(|s| s.path != path);
                self.forget_thumb(path);
                self.in_flight.remove(path);
                if self.viewer.as_deref() == Some(path) {
                    self.close_viewer();
                }
                ShotDeleteOutcome::Deleted
            }
        }
    }

    fn close_viewer(&mut self) {
        self.viewer_decoded = None;
        self.cancel_crop_copy();
        self.viewer = None;
        self.viewer_tex = None;
        self.viewer_err = None;
        self.viewer_pending = None;
    }

    fn reload(&mut self, scope: Scope) {
        self.reset();
        self.unavailable = false;
        if let Some((root, album)) = scope.album(|| directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
            .map(|dirs| dirs.config_dir().to_owned()).unwrap_or_else(client::store::config_dir)) {
            match scan(&root, &album, scope.shared) {
                Ok(shots) => self.shots = shots,
                Err(e) => self.unavailable = e.kind() != std::io::ErrorKind::NotFound || !root.is_dir(),
            }
            self.root = root;
        } else {
            self.unavailable = true;
        }
        self.scope = Some(scope);
    }

    fn current_stamp(root: &Path, path: &Path) -> Option<ShotStamp> {
        shot_stamp(&Folder::image(root, path).ok()?.metadata().ok()?)
    }

    fn entry_current(&self, shot: &ShotEntry) -> bool {
        same_shot(shot.stamp, Self::current_stamp(&self.root, &shot.path))
    }

    fn current_path(&self, path: &Path) -> bool {
        self.shots.iter().find(|shot| shot.path == path)
            .is_some_and(|shot| self.entry_current(shot))
    }

    fn decode_image_capped(root: &Path, path: &Path, expected: Option<ShotStamp>, size: (u32, u32)) -> Result<egui::ColorImage, String> {
        let file = Folder::image(root, path).map_err(|e| e.to_string())?;
        if !same_shot(expected, file.metadata().ok().and_then(|meta| shot_stamp(&meta))) {
            return Err("screenshot identity changed".into());
        }
        let image = Self::decode_file(file, Some(size));
        if !same_shot(expected, Self::current_stamp(root, path)) {
            return Err("screenshot moved or changed".into());
        }
        image
    }

    fn start_crop_ui_from_draft(
        &mut self,
        egui_ctx: &egui::Context,
        draft: crop::CropDraft,
        initial_rect: Option<crop::CropRect>,
    ) -> Result<(), crop::CropError> {
        let dims = draft.dimensions();
        let full = full_crop_rect(dims);
        let rect = initial_rect
            .filter(|r| crop_rect_valid_for(dims, *r))
            .unwrap_or(full);
        let source_rgba = draft.preview(full)?;
        let source_tex = egui_ctx.load_texture(
            format!("shot-crop-src-{}", self.crop_ticket),
            rgba_to_color_image(&source_rgba),
            TextureOptions::LINEAR,
        );
        let preview_tex = if rect == full {
            source_tex.clone()
        } else {
            let preview_rgba = draft.preview(rect)?;
            egui_ctx.load_texture(
                format!("shot-crop-preview-{}", self.crop_ticket),
                rgba_to_color_image(&preview_rgba),
                TextureOptions::LINEAR,
            )
        };
        self.crop_ui = Some(CropUi::Editing {
            draft,
            source_tex,
            preview_tex,
            preview_rect: rect,
            rect,
            drag: None,
            drag_drained: false,
            painted_surface: None,
        });
        Ok(())
    }

    fn enter_crop_mode(
        &mut self,
        egui_ctx: &egui::Context,
        ctx: &mut Ctx,
        initial_rect: Option<crop::CropRect>,
    ) -> bool {
        match self.begin_crop_copy(ctx) {
            Ok(draft) => match self.start_crop_ui_from_draft(egui_ctx, draft, initial_rect) {
                Ok(()) => {
                    egui_ctx.request_repaint();
                    true
                }
                Err(err) => {
                    self.cancel_crop_copy();
                    ctx.toast(crop_error_message(err));
                    false
                }
            },
            Err(err) => {
                self.cancel_crop_copy();
                if err == crop::CropError::Stale {
                    self.refresh_after_delete_mismatch();
                }
                ctx.toast(crop_error_message(err));
                false
            }
        }
    }

    pub(crate) fn decode_file(file: std::fs::File, max_thumb: Option<(u32, u32)>) -> Result<egui::ColorImage, String> {
        use image::ImageDecoder as _;
        let before = file.metadata().ok().and_then(|meta| shot_stamp(&meta))
            .ok_or("screenshot file identity unavailable")?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_SHOT_DIM);
        limits.max_image_height = Some(MAX_SHOT_DIM);
        limits.max_alloc = Some(MAX_SHOT_ALLOC);
        let mut reader = image::ImageReader::new(std::io::BufReader::new(&file))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        reader.limits(limits.clone());
        let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
        // Mirror ImageReader::decode's output buffer reservation because
        // ImageReader::into_decoder only enforces dimension/support limits.
        limits.reserve(decoder.total_bytes()).map_err(|e| e.to_string())?;
        decoder.set_limits(limits).map_err(|e| e.to_string())?;
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut img = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
        img.apply_orientation(orientation);
        if let Some((w, h)) = max_thumb {
            if img.width() > w || img.height() > h {
                img = img.thumbnail(w, h);
            }
        }
        let rgba = img.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        if !same_shot(Some(before), file.metadata().ok().and_then(|meta| shot_stamp(&meta))) {
            return Err("screenshot changed during decode".into());
        }
        Ok(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
    }

    fn next_lease(&mut self, source: ShotSource) -> ShotDecodeLease {
        self.next_request = self.next_request.wrapping_add(1);
        ShotDecodeLease { source, generation: self.generation, request: self.next_request }
    }

    fn forget_thumb(&mut self, path: &Path) {
        self.thumbs.retain(|(key, _)| key.path != path);
    }

    fn use_thumb(&mut self, source: &ShotSource) -> Option<&Option<TextureHandle>> {
        let i = self.thumbs.iter().position(|(key, _)| key.path == source.path)?;
        let entry = self.thumbs.remove(i)?;
        if &entry.0 != source { return None; }
        self.thumbs.push_back(entry);
        self.thumbs.back().map(|(_, texture)| texture)
    }

    fn put_thumb(&mut self, source: ShotSource, texture: Option<TextureHandle>) {
        self.forget_thumb(&source.path);
        if self.thumbs.len() >= SHOT_THUMB_CACHE { self.thumbs.pop_front(); }
        self.thumbs.push_back((source, texture));
    }

    fn request_thumb(&mut self, source: &ShotSource) {
        if self.thumbs.iter().any(|(key, _)| key == source)
            || self.in_flight.contains_key(&source.path)
            || self.in_flight.len() >= SHOT_THUMB_WORKERS
        {
            return;
        }
        let Ok(slot) = SHOT_THUMB_SLOTS.try_acquire() else {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(50));
            return;
        };
        let lease = self.next_lease(source.clone());
        self.in_flight.insert(source.path.clone(), lease.clone());
        let root = self.root.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn_blocking(move || {
            if !tx.is_closed() {
                // Legacy sidecars have no authenticated binding to the current original.
                let image = Self::decode_image_capped(&root, &lease.source.path,
                    Some(lease.source.stamp), (420, 260));
                let _ = tx.send(DecodeResult::Thumb { lease, image });
            }
            drop(slot);
            ctx.request_repaint();
        });
    }

    fn request_full(&mut self) {
        if self.viewer_tex.is_some() || self.viewer_err.is_some() || self.viewer_pending.is_some() {
            return;
        }
        let Some(path) = self.viewer.clone() else { return; };
        let Some(stamp) = self.shots.iter().find(|s| s.path == path).and_then(|s| s.stamp) else {
            self.close_viewer();
            return;
        };
        let Ok(slot) = SHOT_FULL_SLOTS.try_acquire() else {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(50));
            return;
        };
        let lease = self.next_lease(ShotSource { path, stamp });
        self.viewer_pending = Some(lease.clone());
        let root = self.root.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn_blocking(move || {
            if !tx.is_closed() {
                let image = Self::decode_image_capped(&root, &lease.source.path,
                    Some(lease.source.stamp), (1920, 1200));
                let _ = tx.send(DecodeResult::Full { lease, image });
            }
            drop(slot);
            ctx.request_repaint();
        });
    }

    fn drain_decoded(
        &mut self,
        ctx: &egui::Context,
        wanted: &[ShotSource],
        current: impl Fn(&ShotSource) -> bool,
    ) {
        // An offscreen request never becomes current again just because its
        // pathname comes back. Its running worker still owns its physical slot.
        self.in_flight.retain(|_, lease| wanted.contains(&lease.source));
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                DecodeResult::Thumb { lease, image } => {
                    if lease.generation != self.generation
                        || self.in_flight.get(&lease.source.path) != Some(&lease)
                    {
                        continue;
                    }
                    self.in_flight.remove(&lease.source.path);
                    if !current(&lease.source) { continue; }
                    let texture = image.ok().map(|im| ctx.load_texture("shot-thumb", im, TextureOptions::LINEAR));
                    self.put_thumb(lease.source, texture);
                    ctx.request_repaint();
                }
                DecodeResult::Full { lease, image } => {
                    if lease.generation != self.generation || self.viewer_pending.as_ref() != Some(&lease)
                        || self.viewer.as_ref() != Some(&lease.source.path)
                    {
                        continue;
                    }
                    self.viewer_pending = None;
                    if !current(&lease.source) {
                        self.close_viewer();
                        continue;
                    }
                    match image {
                        Ok(im) => {
                            let h = ctx.load_texture("shot-full", im, TextureOptions::LINEAR);
                            self.viewer_tex = Some((lease.source.path.clone(), h));
                            self.viewer_decoded = Some(lease);
                            self.viewer_err = None;
                        }
                        Err(_) => self.viewer_err = Some(t!("Preview unavailable").to_owned()),
                    }
                }
            }
        }
    }
}

// Keep an open handle while listing each directory. As in Big Picture, anchor
// every component below the configured root, including thumbnails, on Linux.
struct Folder {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    handle: std::fs::File,
}

impl Folder {
    fn open(root: &Path, path: &Path) -> std::io::Result<Self> {
        use std::io::ErrorKind::InvalidInput;
        let relative = path.strip_prefix(root).map_err(|_| InvalidInput)?;
        #[cfg(target_os = "linux")]
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "linux")]
        let mut handle = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(root)?;
        #[cfg(not(target_os = "linux"))]
        let mut cursor = root.to_owned();
        for part in relative.components() {
            let std::path::Component::Normal(name) = part else { return Err(InvalidInput.into()) };
            #[cfg(target_os = "linux")]
            {
                handle = std::fs::OpenOptions::new().read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(Self::fd(&handle).join(name))?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                cursor.push(name);
                if !std::fs::symlink_metadata(&cursor)?.is_dir() { return Err(InvalidInput.into()); }
            }
        }
        Ok(Self {
            path: path.to_owned(),
            #[cfg(target_os = "linux")]
            handle,
        })
    }

    #[cfg(target_os = "linux")]
    fn fd(file: &std::fs::File) -> PathBuf {
        use std::os::fd::AsRawFd;
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    fn anchor(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        { Self::fd(&self.handle) }
        #[cfg(not(target_os = "linux"))]
        { self.path.clone() }
    }

    fn image(root: &Path, path: &Path) -> std::io::Result<std::fs::File> {
        use std::io::ErrorKind::InvalidInput;
        let parent = Self::open(root, path.parent().ok_or(InvalidInput)?)?;
        let entry = parent.anchor().join(path.file_name().ok_or(InvalidInput)?);
        if !std::fs::symlink_metadata(&entry)?.is_file() { return Err(InvalidInput.into()); }
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = opts.open(entry)?;
        if !file.metadata()?.is_file() { return Err(InvalidInput.into()); }
        Ok(file)
    }
}

fn scan(root: &Path, album: &Path, shared: bool) -> std::io::Result<Vec<ShotEntry>> {
    let base = Folder::open(root, album)?;
    let mut out = Vec::new();
    for game in std::fs::read_dir(base.anchor())? {
        let game = game?;
        if !game.file_type()?.is_dir() { continue; }
        let Some(app_id) = game.file_name().to_str().and_then(|s| s.parse::<AppId>().ok()) else { continue };
        let mut path = album.join(game.file_name());
        if !shared { path.push("screenshots"); }
        let dir = match Folder::open(root, &path) {
            Ok(dir) => dir,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput) => continue,
            #[cfg(target_os = "linux")]
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => continue,
            Err(e) => return Err(e),
        };
        for file in std::fs::read_dir(dir.anchor())? {
            let file = file?;
            if !file.file_type()?.is_file() { continue; }
            let path = dir.path.join(file.file_name());
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            let kind = match ext.as_str() {
                "jpg" | "jpeg" | "png" => MediaKind::Screenshot,
                "mp4" | "webm" | "mkv" => MediaKind::Clip,
                _ => continue,
            };
            let name = file.file_name().to_string_lossy().into_owned();
            let meta = file.metadata()?;
            let modified = meta.modified().ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            let stamp = shot_stamp(&meta);
            out.push(ShotEntry { app_id, path, name, modified, stamp, kind });
        }
    }
    Ok(out)
}

impl Extension for Screenshots {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: "screenshots",
            name: "Screenshots",
            author: "Aurora",
            description: "View, manage, and organize game screenshots",
            core: true,
            ..Manifest::DEFAULT
        }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("screenshots", "Screenshots", icons::CAMERA).hidden().order(68)]
    }

    fn on_event(&mut self, event: &client::Event, _ctx: &mut Ctx) {
        if matches!(event, client::Event::LoggedOut { .. } | client::Event::LoggedIn { .. }) {
            self.reset();
        }
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        self.reset();
        self.filter_app = game_filter(arg);
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        let owner = (client::store::preview_root().is_none()
            && ctx.state.phase == client::state::Phase::LoggedIn && ctx.state.account != "demo")
            .then_some(ctx.state.steam_id).filter(|id| model::account_id(*id) != 0);
        let shared = self.scope.as_ref().is_some_and(|s| s.owner == owner && s.shared);
        let scope = Scope::new(owner, &ctx.local.steam_root, shared);
        let epoch = ctx.state.launch_epoch;
        if self.scope.as_ref() != Some(&scope) || self.view_epoch != Some(epoch) {
            self.reload(scope);
            self.view_epoch = Some(epoch);
        }
        let viewport = ui.ctx().content_rect();
        let layout = (viewport.width().to_bits(), viewport.height().to_bits(), ui.ctx().pixels_per_point().to_bits());
        let layout_changed = self.layout_stamp.replace(layout).is_some_and(|old| old != layout);
        if layout_changed {
            self.confirm_delete = None;
            self.close_viewer();
        }
        if self.viewer.as_ref().is_some_and(|path| !self.current_path(path)) {
            self.close_viewer();
        }
        let mut thumb_wanted = Vec::new();
        let mut open_shot: Option<PathBuf> = None;
        let mut reload_now = false;
        let mut request_delete: Option<ShotEntry> = None;
        let frame_nr = ui.ctx().cumulative_frame_nr();

        egui::Frame::new().inner_margin(Margin::same(22)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(w::text_bold(format!("{}  {}", icons::CAMERA, t!("Screenshots")), 20.0, t.text));
                ui.add_space(10.0);
                w::pill(ui, t!("Local media only (never modifies Steam VDF)"), t.text_dim, t.surface);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::button(ui, &t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Primary, w::Size::Sm).clicked() {
                        reload_now = true;
                    }
                });
            });
            ui.add_space(10.0);

            ui.horizontal_wrapped(|ui| {
                if w::chip(ui, &t, t!("Current account"), !shared).clicked() && shared {
                    self.reload(Scope::new(owner, &ctx.local.steam_root, false));
                }
                if owner.is_some() && w::chip(ui, &t, t!("Shared local screenshots"), shared).clicked() && !shared {
                    self.reload(Scope::new(owner, &ctx.local.steam_root, true));
                }
                ui.add_space(12.0);
                let previous_kind = self.filter_kind;
                if w::chip(ui, &t, t!("All media"), self.filter_kind.is_none()).clicked() {
                    self.filter_kind = None;
                }
                if w::chip(ui, &t, t!("Screenshots"), self.filter_kind == Some(MediaKind::Screenshot)).clicked() {
                    self.filter_kind = Some(MediaKind::Screenshot);
                }
                if w::chip(ui, &t, t!("Game clips"), self.filter_kind == Some(MediaKind::Clip)).clicked() {
                    self.filter_kind = Some(MediaKind::Clip);
                }
                if previous_kind != self.filter_kind {
                    self.confirm_delete = None;
                    self.close_viewer();
                }
            });
            if self.scope.as_ref().is_some_and(|s| s.shared) {
                ui.label(w::text(t!("These older screenshots have no account information. Open the folder to back them up manually."), 13.0, t.text_dim));
            }
            if self.unavailable {
                ui.label(w::text(t!("Screenshot folder unavailable. Check the account or storage and refresh."), 13.0, t.text_dim));
            }
            let previous = self.filter_app;
            let mut app_counts: BTreeMap<AppId, usize> = BTreeMap::new();
            for s in &self.shots {
                *app_counts.entry(s.app_id).or_insert(0) += 1;
            }
            ui.horizontal(|ui| {
                let selected_label = self
                    .filter_app
                    .map(|id| {
                        ctx.state
                            .app_name(id)
                            .map(String::from)
                            .unwrap_or_else(|| format!("App {id}"))
                    })
                    .unwrap_or_else(|| t!("All games").to_string());
                egui::ComboBox::from_id_salt("shot-app-filter")
                    .selected_text(w::text(selected_label, 13.0, t.text))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(self.filter_app.is_none(), t!("All games")).clicked() {
                            self.filter_app = None;
                        }
                        for (app_id, count) in app_counts {
                            let name = ctx
                                .state
                                .app_name(app_id)
                                .map(String::from)
                                .unwrap_or_else(|| format!("App {app_id}"));
                            if ui.selectable_label(self.filter_app == Some(app_id), format!("{name} ({count})")).clicked() {
                                self.filter_app = Some(app_id);
                            }
                        }
                    });
                ui.add_space(8.0);
                if w::chip(ui, &t, t!("Newest"), self.sort == ShotSort::Newest).clicked() {
                    self.sort = ShotSort::Newest;
                }
                if w::chip(ui, &t, t!("Oldest"), self.sort == ShotSort::Oldest).clicked() {
                    self.sort = ShotSort::Oldest;
                }
                if w::chip(ui, &t, t!("Name"), self.sort == ShotSort::Name).clicked() {
                    self.sort = ShotSort::Name;
                }
            });
            ui.add_space(12.0);

            if previous != self.filter_app {
                self.confirm_delete = None;
                self.close_viewer();
            }
            let visible = filter_entries(&self.shots, self.filter_app, self.filter_kind, self.sort);
            let allow_delete = self.owned_delete_scope().is_some();

            if self.unavailable { return; }
            if visible.is_empty() {
                w::empty(ui, &t, icons::CAMERA, t!("No screenshots yet"), t!("Take screenshots in-game with F12 or from the Shift+Tab overlay."));
                return;
            }

            let width = ui.available_width().max(1.0);
            let cols = ((width + 12.0) / 252.0).floor().max(1.0) as usize;
            let card_w = ((width - 12.0 * (cols as f32 - 1.0)) / cols as f32).clamp(1.0, 280.0);
            let inner_w = (card_w - 16.0).max(1.0);
            let img_h = (inner_w * 9.0 / 16.0).round().max(1.0);

            egui::ScrollArea::vertical().id_salt("shots-grid").auto_shrink([false, false]).show(ui, |ui| {
                for row in visible.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        for shot in row {
                            let game_name = ctx
                                .state
                                .app_name(shot.app_id)
                                .map(String::from)
                                .unwrap_or_else(|| format!("App {}", shot.app_id));
                            // Stable identity across game/name ties, rows, sort and scale.
                            let frame_resp = ui.push_id((shot.app_id, &shot.path, shot.stamp), |ui| egui::Frame::new()
                                .fill(t.surface)
                                .stroke(Stroke::new(1.0, t.border))
                                .corner_radius(t.corner_small())
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_width(inner_w);
                                    let (img_rect, img_resp) = ui.allocate_exact_size(vec2(inner_w, img_h), Sense::click());
                                    if shot.kind == MediaKind::Clip {
                                        ui.painter().rect_filled(img_rect, CornerRadius::same(4), t.raised);
                                        ui.painter().text(
                                            img_rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            format!("{}  {}", icons::PLAY, t!("Game clips")),
                                            w::font_semibold(14.0),
                                            t.accent,
                                        );
                                        if img_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                            if let Some(dir) = self.share_open_folder(&shot.path) {
                                                let _ = open::that_detached(dir);
                                            } else {
                                                ctx.toast(t!("The library changed. Review your selection and try again."));
                                            }
                                        }
                                    } else if ui.is_rect_visible(img_rect) {
                                        let source = shot.stamp.filter(|_| self.entry_current(shot))
                                            .map(|stamp| ShotSource { path: shot.path.clone(), stamp });
                                        if let Some(source) = &source {
                                            thumb_wanted.push(source.clone());
                                        } else {
                                            self.forget_thumb(&shot.path);
                                        }
                                        let thumbnail = source.as_ref().and_then(|key| self.use_thumb(key));
                                        match thumbnail {
                                            Some(Some(tex)) => {
                                                ui.painter().rect_filled(img_rect, CornerRadius::same(4), t.raised);
                                                let ts = tex.size_vec2();
                                                let scale = (img_rect.width() / ts.x.max(1.0)).min(img_rect.height() / ts.y.max(1.0)).min(1.0);
                                                let dst = Rect::from_center_size(img_rect.center(), ts * scale);
                                                ui.painter().image(
                                                    tex.id(),
                                                    dst,
                                                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                                    Color32::WHITE,
                                                );
                                            }
                                            Some(None) => {
                                                ui.painter().text(img_rect.center(), egui::Align2::CENTER_CENTER, t!("Preview unavailable"), w::font(13.0), t.text_dim);
                                            }
                                            None if source.is_none() => {
                                                ui.painter().text(img_rect.center(), egui::Align2::CENTER_CENTER, t!("Preview unavailable"), w::font(13.0), t.text_dim);
                                            }
                                            None => {
                                                w::skeleton(ui, &t, img_rect, CornerRadius::same(4));
                                            }
                                        }
                                        if source.is_some() && !layout_changed && img_resp.on_hover_cursor(egui::CursorIcon::ZoomIn).clicked() {
                                            open_shot = Some(shot.path.clone());
                                        }
                                    }
                                    ui.add_space(6.0);
                                    ui.add(egui::Label::new(w::text_semibold(&game_name, 13.0, t.text)).truncate());
                                    ui.horizontal(|ui| {
                                        let when = if shot.modified > 0 { ui::date(shot.modified) } else { shot.name.clone() };
                                        ui.add(egui::Label::new(w::text(when, 11.5, t.text_dim)).truncate());
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if allow_delete && w::icon_button(ui, &t, icons::TRASH, t!("Delete"), false, 0).clicked() {
                                                request_delete = Some(shot.clone());
                                            }
                                            if w::icon_button(ui, &t, icons::COPY, t!("Copy path"), false, 0).clicked() {
                                                if let Some(p) = self.share_copy_path(&shot.path) {
                                                    ui.ctx().copy_text(p);
                                                    ctx.toast(t!("Screenshot path copied"));
                                                } else {
                                                    ctx.toast(t!("The library changed. Review your selection and try again."));
                                                }
                                            }
                                            if w::icon_button(ui, &t, icons::FOLDER, t!("Open folder"), false, 0).clicked() {
                                                if let Some(dir) = self.share_open_folder(&shot.path) {
                                                    let _ = open::that_detached(dir);
                                                } else {
                                                    ctx.toast(t!("The library changed. Review your selection and try again."));
                                                }
                                            }
                                        });
                                    });
                                })
                                .response).inner;
                            if frame_resp.hovered() {
                                ui.painter().rect_stroke(frame_resp.rect, t.corner_small(), Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
                            }
                        }
                    });
                    ui.add_space(12.0);
                }
            });
        });

        if !reload_now && !layout_changed && self.confirm_delete.is_none()
            && let Some(shot) = request_delete
        {
            if let Some(review) = self.begin_delete(&shot, frame_nr) {
                self.cancel_crop_copy();
                self.confirm_delete = Some(review);
            } else {
                reload_now = true;
                ctx.toast(t!("The library changed. Review your selection and try again."));
            }
        }

        if reload_now {
            if let Some(scope) = self.scope.clone() { self.reload(scope); }
            ui.ctx().request_repaint();
        } else {
            if let Some(path) = open_shot.filter(|p| visible(&self.shots, self.filter_app, self.filter_kind, p) && self.current_path(p)) {
                self.close_viewer();
                self.viewer = Some(path);
            }
            // At this point the actual scrolled viewport is known. Validate
            // the launch stamp before allocating any finished texture.
            let root = self.root.clone();
            self.drain_decoded(ui.ctx(), &thumb_wanted, |source| {
                Self::current_stamp(&root, &source.path) == Some(source.stamp)
            });
            self.request_full();
            for source in &thumb_wanted { self.request_thumb(source); }
        }

        // Confirm-gated local delete modal (Cancel is first and default-focused).
        if let Some(review) = self.confirm_delete.clone() {
            let opened_frame = review.opened_frame;
            let mut cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let mut confirm = false;
            let modal_id = egui::Id::unique(("shot-delete-confirm", opened_frame, review.generation,
                &review.source.path, review.source.stamp));
            let modal = ui::widgets::modal(ui.ctx(), modal_id).show(ui.ctx(), |ui| {
                ui.set_width(440.0);
                ui.label(w::text(icons::TRASH, 26.0, t.danger));
                ui.label(w::text_bold(t!("Delete this screenshot?"), 18.0, t.text));
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(&review.name, 13.5, t.text)).truncate());
                ui.add(egui::Label::new(w::text(t!("This permanently deletes the screenshot file from this device."), 13.0, t.text_dim)).wrap());
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let cancel_btn = w::button(ui, &t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
                    if frame_nr == opened_frame {
                        cancel_btn.request_focus();
                    }
                    if cancel_btn.clicked() {
                        cancel = true;
                    }
                    if w::button(ui, &t, Some(icons::TRASH), t!("Confirm delete"), w::Kind::Danger, w::Size::Md).clicked() {
                        confirm = true;
                    }
                });
            });
            if cancel || modal.should_close() {
                self.confirm_delete = None;
            } else if !self.delete_review_current(&review) {
                self.refresh_after_delete_mismatch();
                ctx.toast(t!("The library changed. Review your selection and try again."));
            } else if confirm && frame_nr > opened_frame
                && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            {
                match self.delete_confirmed(&review) {
                    ShotDeleteOutcome::Deleted => ctx.toast(t!("Screenshot deleted")),
                    ShotDeleteOutcome::Stale => {
                        self.refresh_after_delete_mismatch();
                        ctx.toast(t!("The library changed. Review your selection and try again."));
                    }
                    ShotDeleteOutcome::Failed => {
                        self.refresh_after_delete_mismatch();
                        ctx.toast(t!("Couldn't delete screenshot"));
                    }
                }
            }
        }

        // Lightbox preview modal
        if let Some(view_path) = self.viewer.clone() {
            let crop_still_current = match self.crop_ui.as_ref() {
                Some(CropUi::Editing { draft, .. }) => draft.is_current(self, ctx),
                Some(CropUi::Reviewing { review, .. }) => review.is_current(self, ctx),
                None => true,
            };
            if !crop_still_current {
                self.cancel_crop_copy();
                ctx.toast(crop_error_message(crop::CropError::Stale));
            }
            enum CropAction {
                None,
                Start,
                CancelCrop,
                Preview,
                Adjust(crop::CropRect),
                ConfirmSave,
            }
            let input_pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
            let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let mut close = escape && self.crop_ui.is_none();
            let mut crop_action = if escape && self.crop_ui.is_some() {
                CropAction::CancelCrop
            } else {
                CropAction::None
            };
            let mut lightbox_delete: Option<ShotEntry> = None;
            let displayed = self.shots.iter().find(|shot| shot.path == view_path).cloned();
            let allow_delete = self.owned_delete_scope().is_some() && self.confirm_delete.is_none();
            let allow_crop = self.crop_ui.is_none() && self.can_begin_crop_copy(ctx);
            let crop_ticket = self.crop_ticket;
            let mut crop_state = self.crop_ui.take();
            let width = (viewport.width() - 48.0).clamp(1.0, 820.0);
            let height = (viewport.height() - 160.0).clamp(1.0, 480.0);
            ui::widgets::modal(ui.ctx(), egui::Id::unique("screenshot-viewer-modal")).show(ui.ctx(), |ui| {
                ui.set_width(width);
                let name = view_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                ui.add(egui::Label::new(w::text_semibold(&name, 14.5, t.text)).truncate());
                ui.horizontal_wrapped(|ui| {
                    if w::button(ui, &t, Some(icons::X), t!("Close"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        close = true;
                    }
                    if crop_state.is_none() {
                        if allow_crop
                            && w::button(ui, &t, Some(icons::SLIDERS), t!("Crop screenshot"), w::Kind::Secondary, w::Size::Sm).clicked()
                            && input_pass
                        {
                            crop_action = CropAction::Start;
                        }
                        if allow_delete && w::button(ui, &t, Some(icons::TRASH), t!("Delete"), w::Kind::Danger, w::Size::Sm).clicked() {
                            lightbox_delete = displayed.clone();
                        }
                        if w::button(ui, &t, Some(icons::COPY), t!("Copy path"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            if let Some(p) = self.share_copy_path(&view_path) {
                                ui.ctx().copy_text(p);
                                ctx.toast(t!("Screenshot path copied"));
                            } else {
                                ctx.toast(t!("The library changed. Review your selection and try again."));
                            }
                        }
                        if w::button(ui, &t, Some(icons::FOLDER), t!("Open folder"), w::Kind::Primary, w::Size::Sm).clicked() {
                            if let Some(dir) = self.share_open_folder(&view_path) {
                                let _ = open::that_detached(dir);
                            } else {
                                ctx.toast(t!("The library changed. Review your selection and try again."));
                            }
                        }
                    } else {
                        w::pill(ui, t!("Crop screenshot"), t.accent, t.raised);
                    }
                });
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(view_path.display().to_string(), 11.5, t.text_dim)).truncate());
                ui.add_space(6.0);
                match &mut crop_state {
                    None => {
                        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
                        match &self.viewer_tex {
                            Some((p, tex)) if *p == view_path => {
                                let ts = tex.size_vec2();
                                let scale = (rect.width() / ts.x.max(1.0)).min(rect.height() / ts.y.max(1.0)).min(1.0);
                                let sz = ts * scale;
                                let dst = Rect::from_center_size(rect.center(), sz);
                                ui.painter().image(
                                    tex.id(),
                                    dst,
                                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                            }
                            _ => {
                                if let Some(err) = &self.viewer_err {
                                    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, err, w::font(13.0), t.danger);
                                } else {
                                    ui.put(Rect::from_center_size(rect.center(), vec2(32.0, 32.0)), egui::Spinner::new().size(28.0).color(t.accent));
                                }
                            }
                        }
                    }
                    Some(CropUi::Editing {
                        draft,
                        source_tex,
                        preview_tex,
                        preview_rect,
                        rect,
                        drag,
                        drag_drained,
                        painted_surface,
                    }) => {
                        let src_dims = draft.dimensions();
                        ui.horizontal_wrapped(|ui| {
                            w::pill(ui, &format!("{}×{} px", src_dims.0, src_dims.1), t.text_dim, t.raised);
                            ui.label(w::text_semibold(
                                format!("{}×{} px  ({}, {})", rect.width, rect.height, rect.x, rect.y),
                                12.5,
                                t.text,
                            ));
                        });
                        ui.add_space(6.0);
                        let paint_canvas = |ui: &mut Ui,
                                            canvas_w: f32,
                                            stage_h: f32,
                                            rect: &mut crop::CropRect,
                                            drag: &mut Option<CropDrag>,
                                            drag_drained: &mut bool,
                                            painted_surface: &mut Option<CropSurface>| {
                            let (stage_rect, stage_resp) = ui.allocate_exact_size(vec2(canvas_w, stage_h), Sense::drag());
                            ui.painter().rect_filled(stage_rect, CornerRadius::same(4), t.raised);
                            let canvas = fit_crop_canvas(stage_rect, src_dims);
                            let mut crop_owned = false;
                            if input_pass {
                                let (events, primary_down, touches_down, zoomed, focused) = ui.input(|i| (
                                    i.events.clone(), i.pointer.primary_down(), i.any_touches(), i.zoom_delta() != 1.0,
                                    i.raw.focused && i.viewport().focused != Some(false)
                                        && i.viewport().minimized != Some(true),
                                ));
                                let surface = canvas.and_then(|canvas| {
                                    let hit = canvas.intersect(stage_resp.interact_rect).intersect(ui.clip_rect());
                                    (focused && ui.is_enabled() && ui.is_visible() && hit.is_positive()).then_some(CropSurface {
                                        canvas, hit, pixels_per_point: ui.ctx().pixels_per_point(), layer: ui.layer_id(),
                                    })
                                });
                                // An onset belongs only to a surface painted
                                // in the previous layout, not to a new crop or
                                // a canvas after scrolling/reflow.
                                let stable_surface = surface.filter(|s| Some(*s) == *painted_surface);
                                *painted_surface = surface;
                                crop_owned = apply_crop_drag(src_dims, rect, drag, drag_drained, stable_surface,
                                    &events, primary_down, touches_down, zoomed, |pos| ui.ctx().layer_id_at(pos));
                            }
                            if let Some(canvas) = canvas {
                                ui.painter().image(
                                    source_tex.id(),
                                    canvas,
                                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                                let inside = crop_screen_rect(src_dims, *rect, canvas);
                                let shade = Color32::from_black_alpha(154);
                                for outside in [
                                    Rect::from_min_max(canvas.min, egui::pos2(canvas.right(), inside.top())),
                                    Rect::from_min_max(egui::pos2(canvas.left(), inside.bottom()), canvas.max),
                                    Rect::from_min_max(
                                        egui::pos2(canvas.left(), inside.top()),
                                        egui::pos2(inside.left(), inside.bottom()),
                                    ),
                                    Rect::from_min_max(
                                        egui::pos2(inside.right(), inside.top()),
                                        egui::pos2(canvas.right(), inside.bottom()),
                                    ),
                                ] {
                                    if outside.is_positive() {
                                        ui.painter().rect_filled(outside, CornerRadius::ZERO, shade);
                                    }
                                }
                                ui.painter().rect_stroke(
                                    inside,
                                    CornerRadius::ZERO,
                                    Stroke::new(2.0, t.accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let _ = stage_resp.on_hover_cursor(egui::CursorIcon::Crosshair);
                            crop_owned
                        };
                        let paint_preview = |ui: &mut Ui,
                                             preview_w: f32,
                                             preview_h: f32,
                                             rect: crop::CropRect,
                                             preview_tex: &TextureHandle| {
                            ui.label(w::text_semibold(t!("Preview"), 12.0, t.text_dim));
                            let (prev_box, _) = ui.allocate_exact_size(vec2(preview_w, preview_h), Sense::hover());
                            ui.painter().rect_filled(prev_box, CornerRadius::same(4), t.raised);
                            if let Some(dst) = fit_crop_canvas(prev_box, (rect.width, rect.height)) {
                                ui.painter().image(
                                    preview_tex.id(),
                                    dst,
                                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                            }
                        };
                        let crop_owned = if width >= 520.0 {
                            let stage_h = (height - 124.0).clamp(110.0, 320.0);
                            let canvas_w = ((width - 12.0) * 0.68).max(1.0);
                            let preview_w = (width - 12.0 - canvas_w).max(1.0);
                            ui.horizontal(|ui| {
                                let crop_owned = paint_canvas(ui, canvas_w, stage_h, rect, drag, drag_drained, painted_surface);
                                if drag.is_none() {
                                    refresh_edit_preview(
                                        ui.ctx(),
                                        crop_ticket,
                                        draft,
                                        *rect,
                                        preview_tex,
                                        preview_rect,
                                    );
                                }
                                ui.add_space(12.0);
                                ui.vertical(|ui| {
                                    paint_preview(ui, preview_w, (stage_h - 22.0).max(60.0), *rect, preview_tex);
                                });
                                crop_owned
                            }).inner
                        } else {
                            let stage_h = (height - 180.0).clamp(90.0, 220.0);
                            let crop_owned = paint_canvas(ui, width, stage_h, rect, drag, drag_drained, painted_surface);
                            if drag.is_none() {
                                refresh_edit_preview(
                                    ui.ctx(),
                                    crop_ticket,
                                    draft,
                                    *rect,
                                    preview_tex,
                                    preview_rect,
                                );
                            }
                            ui.add_space(6.0);
                            paint_preview(ui, width, 84.0, *rect, preview_tex);
                            crop_owned
                        };
                        ui.add_space(8.0);
                        let coarse = ui.input(|i| i.modifiers.shift);
                        let mut nudged = false;
                        ui.horizontal_wrapped(|ui| {
                            for (edge, label, axis) in [
                                (CropEdge::Left, t!("Left"), src_dims.0),
                                (CropEdge::Top, t!("Top"), src_dims.1),
                                (CropEdge::Right, t!("Right"), src_dims.0),
                                (CropEdge::Bottom, t!("Bottom"), src_dims.1),
                            ] {
                                let step = if coarse { (axis / 20).max(1) as i32 } else { 1 };
                                ui.push_id(("shot-crop-edge", crop_ticket, edge as u8), |ui| {
                                    ui.label(w::text(label, 12.0, t.text_dim));
                                    if w::button(ui, &t, None, "\u{2212}", w::Kind::Secondary, w::Size::Sm).clicked()
                                        && input_pass
                                    && !crop_owned
                                    {
                                        *rect = nudge_crop_rect(src_dims, *rect, edge, -step);
                                        *drag = None;
                                        *drag_drained = false;
                                        nudged = true;
                                    }
                                    if w::button(ui, &t, None, "+", w::Kind::Secondary, w::Size::Sm).clicked()
                                        && input_pass
                                    && !crop_owned
                                    {
                                        *rect = nudge_crop_rect(src_dims, *rect, edge, step);
                                        *drag = None;
                                        *drag_drained = false;
                                        nudged = true;
                                    }
                                });
                                ui.add_space(6.0);
                            }
                        });
                        if nudged {
                            refresh_edit_preview(ui.ctx(), crop_ticket, draft, *rect, preview_tex, preview_rect);
                            ui.ctx().request_repaint();
                        }
                        ui.add_space(8.0);
                        ui.push_id(("shot-crop-edit-actions", crop_ticket), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if w::button(ui, &t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Sm).clicked()
                                    && input_pass
                                    && !crop_owned
                                {
                                    crop_action = CropAction::CancelCrop;
                                }
                                if w::button(ui, &t, Some(icons::RESTORE), t!("Reset"), w::Kind::Secondary, w::Size::Sm).clicked()
                                    && input_pass
                                    && !crop_owned
                                {
                                    *rect = full_crop_rect(src_dims);
                                    *drag = None;
                                    *drag_drained = false;
                                    refresh_edit_preview(
                                        ui.ctx(),
                                        crop_ticket,
                                        draft,
                                        *rect,
                                        preview_tex,
                                        preview_rect,
                                    );
                                    ui.ctx().request_repaint();
                                }
                                if w::button(ui, &t, Some(icons::EYE), t!("Preview"), w::Kind::Primary, w::Size::Sm).clicked()
                                    && input_pass
                                    && !crop_owned
                                    && drag.is_none()
                                    && !*drag_drained
                                {
                                    crop_action = CropAction::Preview;
                                }
                            });
                        });
                    }
                    Some(CropUi::Reviewing {
                        review,
                        preview_tex,
                        shown_frame,
                    }) => {
                        let review_dims = review.dimensions();
                        let review_rect = review.rect();
                        let reviewed_frame = review.reviewed_frame();
                        let first_shown = shown_frame.is_none();
                        ui.horizontal_wrapped(|ui| {
                            w::pill(ui, &format!("{}×{} px", review_dims.0, review_dims.1), t.accent, t.raised);
                            ui.label(w::text(format!("({}, {})", review_rect.x, review_rect.y), 12.0, t.text_dim));
                        });
                        ui.add_space(6.0);
                        let review_h = (height - 88.0).clamp(110.0, 360.0);
                        let (stage, _) = ui.allocate_exact_size(vec2(width, review_h), Sense::hover());
                        ui.painter().rect_filled(stage, CornerRadius::same(4), t.raised);
                        let review_painted = if let Some(dst) = fit_crop_canvas(stage, review_dims) {
                            ui.painter().image(
                                preview_tex.id(),
                                dst,
                                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            ui.is_visible() && ui.is_enabled() && dst.intersect(ui.clip_rect()).is_positive()
                        } else { false };
                        let confirm_ready = input_pass
                            && review_painted
                            && frame_nr > reviewed_frame
                            && shown_frame.is_some_and(|seen| frame_nr > seen);
                        ui.add_space(8.0);
                        ui.push_id(("shot-crop-review-actions", crop_ticket, reviewed_frame), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                let cancel_btn = w::button(ui, &t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
                                if first_shown {
                                    cancel_btn.request_focus();
                                }
                                if cancel_btn.clicked() && input_pass {
                                    crop_action = CropAction::CancelCrop;
                                }
                                if w::button(ui, &t, Some(icons::SLIDERS), t!("Adjust"), w::Kind::Secondary, w::Size::Md).clicked()
                                    && confirm_ready
                                {
                                    crop_action = CropAction::Adjust(review_rect);
                                }
                                let save_clicked = ui
                                    .add_enabled_ui(confirm_ready, |ui| {
                                        w::button(ui, &t, Some(icons::CHECK), t!("Save cropped copy"), w::Kind::Primary, w::Size::Md)
                                            .clicked()
                                    })
                                    .inner;
                                if save_clicked && confirm_ready {
                                    crop_action = CropAction::ConfirmSave;
                                }
                            });
                        });
                        observe_crop_review_presentation(shown_frame, frame_nr, review_painted, ui.ctx().will_discard());
                        if first_shown && shown_frame.is_some() {
                            ui.ctx().request_repaint();
                        }
                    }
                }
            });
            if close {
                drop(crop_state);
                self.close_viewer();
            } else if self.confirm_delete.is_none() && let Some(shot) = lightbox_delete {
                drop(crop_state);
                self.cancel_crop_copy();
                if let Some(review) = self.begin_delete(&shot, frame_nr) {
                    self.confirm_delete = Some(review);
                } else {
                    self.refresh_after_delete_mismatch();
                    ctx.toast(t!("The library changed. Review your selection and try again."));
                }
            } else {
                match crop_action {
                    CropAction::None => {
                        self.crop_ui = crop_state;
                    }
                    CropAction::Start => {
                        self.crop_ui = crop_state;
                        if self.crop_ui.is_none() && self.confirm_delete.is_none() && input_pass {
                            self.enter_crop_mode(ui.ctx(), ctx, None);
                        }
                    }
                    CropAction::CancelCrop => {
                        if let Some(CropUi::Reviewing { review, .. }) = crop_state {
                            let _ = self.confirm_crop_copy(ctx, review, false);
                        } else {
                            drop(crop_state);
                            self.cancel_crop_copy();
                        }
                        ui.ctx().request_repaint();
                    }
                    CropAction::Preview => {
                        if let Some(CropUi::Editing { draft, rect, .. }) = crop_state {
                            match self.review_crop_copy(ctx, draft, rect) {
                                Ok(review) => {
                                    let preview_rgba = review.preview();
                                    let preview_tex = ui.ctx().load_texture(
                                        format!("shot-crop-review-{}", self.crop_ticket),
                                        rgba_to_color_image(&preview_rgba),
                                        TextureOptions::LINEAR,
                                    );
                                    self.crop_ui = Some(CropUi::Reviewing {
                                        review,
                                        preview_tex,
                                        shown_frame: None,
                                    });
                                    ui.ctx().request_repaint();
                                }
                                Err(err) => {
                                    self.cancel_crop_copy();
                                    if err == crop::CropError::Stale {
                                        self.refresh_after_delete_mismatch();
                                    }
                                    ctx.toast(crop_error_message(err));
                                }
                            }
                        } else {
                            self.crop_ui = crop_state;
                        }
                    }
                    CropAction::Adjust(rect) => {
                        drop(crop_state);
                        if self.confirm_delete.is_none() && input_pass {
                            self.enter_crop_mode(ui.ctx(), ctx, Some(rect));
                        } else {
                            self.cancel_crop_copy();
                        }
                    }
                    CropAction::ConfirmSave => {
                        if let Some(CropUi::Reviewing { review, shown_frame, .. }) = crop_state {
                            if input_pass
                                && frame_nr > review.reviewed_frame()
                                && shown_frame.is_some_and(|seen| frame_nr > seen)
                            {
                                match self.confirm_crop_copy(ctx, review, true) {
                                    Ok(_copy) => {
                                        self.refresh_after_delete_mismatch();
                                        ctx.toast(t!("Cropped copy saved"));
                                    }
                                    Err(crop::CropError::PublicationUnconfirmed) => {
                                        self.refresh_after_delete_mismatch();
                                        ctx.toast(crop_error_message(crop::CropError::PublicationUnconfirmed));
                                    }
                                    Err(crop::CropError::Stale) => {
                                        self.refresh_after_delete_mismatch();
                                        ctx.toast(crop_error_message(crop::CropError::Stale));
                                    }
                                    Err(err) => {
                                        ctx.toast(crop_error_message(err));
                                    }
                                }
                            } else {
                                let _ = self.confirm_crop_copy(ctx, review, false);
                            }
                        } else {
                            self.crop_ui = crop_state;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod screenshot_scope_tests {
    use super::*;

    fn base() -> PathBuf {
        if cfg!(windows) { "D:/fixture".into() } else { "/fixture".into() }
    }

    #[test]
    fn wave3_visible_actions_agree_with_gallery_after_a_filter_change() {
        let make = |id, name: &str, kind| ShotEntry {
            app_id: id, name: name.into(), path: base().join(id.to_string()).join(name), modified: 10, stamp: None, kind,
        };
        let rows = [make(42, "a.png", MediaKind::Screenshot), make(42, "b.mp4", MediaKind::Clip),
            make(43, "a.png", MediaKind::Screenshot)];
        for app in [None, Some(42), Some(43)] {
            for kind in [None, Some(MediaKind::Clip), Some(MediaKind::Screenshot)] {
                for order in [ShotSort::Newest, ShotSort::Oldest, ShotSort::Name] {
                    let displayed = filter_entries(&rows, app, kind, order);
                    for entry in &rows {
                        assert_eq!(visible(&rows, app, kind, &entry.path), displayed.contains(entry));
                    }
                    let reversed: Vec<_> = rows.iter().rev().cloned().collect();
                    assert_eq!(displayed, filter_entries(&reversed, app, kind, order));
                }
            }
        }
    }

    #[test]
    fn w53_m28v_local_backup_requires_the_current_visible_media_receipt() {
        let source = fixture_shot();
        let path = &source.path;
        let row = ShotEntry {
            app_id: 42, name: "same-name.png".into(), path: path.clone(), modified: 10,
            stamp: Some(source.stamp), kind: MediaKind::Screenshot,
        };
        let rows = std::slice::from_ref(&row);
        let approve = |file: &Path| {
            assert_eq!(file, path);
            Some(source.stamp)
        };
        assert!(backup_path_is_current(rows, Some(42), Some(MediaKind::Screenshot), path, approve));
        assert!(!backup_path_is_current(rows, Some(42), None, path, |_| None));

        // Refresh returns a new receipt for the same name. The old row no
        // longer authorizes an action even though there is still a file.
        let next = ShotStamp {
            len: source.stamp.len + 1,
            ..source.stamp
        };
        assert!(!backup_path_is_current(rows, Some(42), None, path, |_| Some(next)));
        let refreshed = ShotEntry { stamp: Some(next), ..row.clone() };
        assert!(backup_path_is_current(&[refreshed.clone()], Some(42), None, path, |_| Some(next)));

        for (app, kind) in [(Some(43), None), (None, Some(MediaKind::Clip))] {
            assert!(!backup_path_is_current(rows, app, kind, path, |_| panic!("hidden row")));
        }
        assert!(!backup_path_is_current(&[row, refreshed], None, None, path, |_| panic!("ambiguous row")));
    }

    #[test]
    fn only_the_selected_account_is_addressable() {
        for invalid in [None, Some(0), Some(1u64 << 32)] {
            assert!(Scope::new(invalid, &base(), false).album(|| panic!()).is_none());
            assert!(Scope::new(invalid, &base(), true).album(|| panic!()).is_none());
        }
        assert!(Scope::new(Some(7), Path::new("relative"), false).album(|| panic!()).is_none());
        for id in [7, 19] {
            let scope = Scope::new(Some((1u64 << 32) + id), &base(), false);
            let (_, path) = scope.album(|| panic!()).unwrap();
            assert_eq!(path, base().join(format!("userdata/{id}/760/remote")));
        }
    }

    #[test]
    fn shared_legacy_is_explicit_and_keeps_the_game_filter() {
        let normal = Scope::new(Some(7), &base(), false);
        let local = Scope::new(Some(7), &base(), true);
        assert_ne!(normal, local);
        let (_, folder) = local.album(|| base().join("config")).unwrap();
        let path = folder.join("42/photo.png");
        assert_eq!(path, base().join("config/screenshots/42/photo.png"));
        let shots = [ShotEntry { app_id: 42, name: "photo.png".into(), path: path.clone(), modified: 0, stamp: None, kind: MediaKind::Screenshot }];
        assert!(visible(&shots, game_filter(Some(" 42 ")), None, &path));
        assert!(!visible(&shots, game_filter(Some("43")), None, &path));
        assert!(!visible(&shots, None, None, &base().join("elsewhere/photo.png")));
        assert!(visible(&shots, None, None, &path));
    }

    #[test]
    fn filter_entries_separates_all_screenshots_and_clips_via_media_manager() {
        let shots = [
            ShotEntry { app_id: 42, name: "a.png".into(), path: base().join("42/a.png"), modified: 100, stamp: None, kind: MediaKind::Screenshot },
            ShotEntry { app_id: 42, name: "b.mp4".into(), path: base().join("42/b.mp4"), modified: 200, stamp: None, kind: MediaKind::Clip },
            ShotEntry { app_id: 730, name: "c.jpg".into(), path: base().join("730/c.jpg"), modified: 150, stamp: None, kind: MediaKind::Screenshot },
        ];
        let all = filter_entries(&shots, None, None, ShotSort::Newest);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].name, "b.mp4");

        let only_shots = filter_entries(&shots, None, Some(MediaKind::Screenshot), ShotSort::Name);
        assert_eq!(only_shots.len(), 2);
        assert!(only_shots.iter().all(|s| s.kind == MediaKind::Screenshot));

        let only_clips = filter_entries(&shots, Some(42), Some(MediaKind::Clip), ShotSort::Newest);
        assert_eq!(only_clips.len(), 1);
        assert_eq!(only_clips[0].name, "b.mp4");
    }

    #[test]
    fn shared_legacy_screenshots_are_strictly_read_only_and_owned_delete_works() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        // This pre-existing filesystem regression is confined to a unique
        // synthetic temp fixture, never any actual album or fixed pathname.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        let dir = root.join("userdata/7/760/remote/42/screenshots");
        let thumbs = dir.join("thumbnails");
        std::fs::create_dir_all(&thumbs).unwrap();
        let shot = dir.join("20261217120000_1.png");
        let thumb = thumbs.join("20261217120000_1.png");
        std::fs::write(&shot, b"fake-png").unwrap();
        std::fs::write(&thumb, b"fake-thumb").unwrap();

        let mut gallery = Screenshots::new(rt.handle().clone(), egui::Context::default());
        gallery.root = root.clone();
        gallery.view_epoch = Some(1);
        let stamp = Screenshots::current_stamp(&root, &shot).unwrap();
        let source = ShotSource { path: shot.clone(), stamp };
        let displayed = ShotEntry {
            app_id: 42,
            name: "20261217120000_1.png".into(),
            path: shot.clone(),
            modified: 100,
            stamp: Some(stamp),
            kind: MediaKind::Screenshot,
        };
        gallery.shots = vec![displayed.clone()];

        // Shared scope MUST refuse deletion even when the exact file exists.
        gallery.scope = Some(Scope::new(Some(7), &root, true));
        assert!(!gallery.can_delete(&source));
        assert!(gallery.begin_delete(&displayed, 3).is_none());
        assert!(shot.exists() && thumb.exists());

        // Owned scope allows validated local share and confirm-gated delete.
        gallery.scope = Some(Scope::new(Some(7), &root, false));
        assert!(gallery.share_copy_path(&shot).is_some());
        assert!(gallery.can_delete(&source));
        let review = gallery.begin_delete(&displayed, 4).unwrap();
        assert_eq!(review.source, source);
        assert_eq!(review.thumbnail.as_ref().map(|s| &s.path), Some(&thumb));
        // Even a real owned ticket loses authority when switching to shared.
        gallery.confirm_delete = Some(review.clone());
        gallery.scope = Some(Scope::new(Some(7), &root, true));
        assert_eq!(gallery.delete_confirmed(&review), ShotDeleteOutcome::Stale);
        assert!(shot.exists() && thumb.exists());

        gallery.scope = Some(Scope::new(Some(7), &root, false));
        let review = gallery.begin_delete(&displayed, 5).unwrap();
        gallery.confirm_delete = Some(review.clone());
        assert_eq!(gallery.delete_confirmed(&review), ShotDeleteOutcome::Deleted);
        assert!(!shot.exists());
        assert!(!thumb.exists());
        assert!(gallery.shots.is_empty());
        assert_eq!(gallery.delete_confirmed(&review), ShotDeleteOutcome::Stale);
    }

    #[test]
    fn old_decodes_cannot_return_after_switch_refresh_or_navigation() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut gallery = Screenshots::new(rt.handle().clone(), ctx.clone());
        let source = fixture_shot();
        gallery.viewer = Some(source.path.clone());
        let lease = gallery.next_lease(source.clone());
        gallery.in_flight.insert(source.path.clone(), lease.clone());
        gallery.put_thumb(source.clone(), None);
        let old = gallery.tx.clone();
        gallery.reset();
        gallery.reset();
        assert!(old.send(DecodeResult::Thumb { lease: lease.clone(), image: Err(String::new()) }).is_err());
        assert!(gallery.viewer.is_none() && gallery.thumbs.is_empty() && gallery.in_flight.is_empty());
        gallery.viewer = Some(source.path.clone());
        gallery.viewer_pending = Some(gallery.next_lease(source));
        gallery.tx.send(DecodeResult::Full { lease, image: Err(String::new()) }).unwrap();
        gallery.drain_decoded(&ctx, &[], |_| true);
        assert!(gallery.viewer_err.is_none() && gallery.viewer_pending.is_some());
    }

    fn fixture_shot() -> ShotSource {
        ShotSource {
            path: base().join("synthetic.png"),
            stamp: ShotStamp {
                len: 8, modified: std::time::UNIX_EPOCH, created: None,
                #[cfg(unix)]
                inode: (1, 2, 3, 4),
            },
        }
    }

    #[test]
    fn w52_desktop_late_thumb_replies_never_replace_the_current_texture() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut gallery = Screenshots::new(rt.handle().clone(), ctx.clone());
        let old = fixture_shot();
        let mut new = old.clone();
        new.stamp.len += 1;
        let stale = gallery.next_lease(old);
        let fresh = gallery.next_lease(new.clone());
        gallery.in_flight.insert(new.path.clone(), fresh.clone());
        let blue = || Ok(egui::ColorImage::filled([2, 2], Color32::BLUE));
        gallery.tx.send(DecodeResult::Thumb { lease: fresh, image: blue() }).unwrap();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            gallery.drain_decoded(ui.ctx(), std::slice::from_ref(&new), |key| key == &new);
        });
        let id = textures.with_frame(&mut out, |frame, output| {
            let id = gallery.use_thumb(&new).unwrap().as_ref().unwrap().id();
            assert!(output.textures_delta.set.iter().any(|(updated, _)| *updated == id));
            assert_eq!(
                frame.image(id).expect("fresh thumbnail must be resident").pixels.as_slice(),
                &[Color32::BLUE; 4],
            );
            id
        });

        for late in [Err("synthetic late failure".to_owned()),
            Ok(egui::ColorImage::filled([2, 2], Color32::RED))]
        {
            gallery.tx.send(DecodeResult::Thumb { lease: stale.clone(), image: late }).unwrap();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                gallery.drain_decoded(ui.ctx(), std::slice::from_ref(&new), |_| panic!("stale source probed"));
            });
            textures.with_frame(&mut out, |frame, output| {
                assert_eq!(gallery.use_thumb(&new).unwrap().as_ref().unwrap().id(), id);
                assert!(!output.textures_delta.set.iter().any(|(updated, _)| *updated == id));
                assert!(!output.textures_delta.free.contains(&id));
                assert_eq!(
                    frame.image(id).expect("current thumbnail must stay resident").pixels.as_slice(),
                    &[Color32::BLUE; 4],
                );
            });
        }
    }

    #[test]
    fn w52_desktop_scroll_revokes_pending_and_bounds_the_lru() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut gallery = Screenshots::new(rt.handle().clone(), ctx.clone());
        let source = fixture_shot();
        let lease = gallery.next_lease(source.clone());
        gallery.in_flight.insert(source.path.clone(), lease.clone());
        gallery.drain_decoded(&ctx, &[], |_| panic!("offscreen source probed"));
        assert!(gallery.in_flight.is_empty());
        gallery.tx.send(DecodeResult::Thumb {
            lease, image: Ok(egui::ColorImage::filled([2, 2], Color32::RED)),
        }).unwrap();
        gallery.drain_decoded(&ctx, std::slice::from_ref(&source), |_| panic!("revoked source probed"));
        assert!(gallery.thumbs.is_empty());
        for n in 0..(SHOT_THUMB_CACHE + 5) {
            let mut key = source.clone();
            key.path = base().join(format!("fixture-{n}.png"));
            gallery.put_thumb(key, None);
        }
        assert_eq!(gallery.thumbs.len(), SHOT_THUMB_CACHE);
        assert_eq!(gallery.thumbs.front().unwrap().0.path, base().join("fixture-5.png"));
    }

    #[test]
    fn w37_shot_stamp_rejects_missing_and_replacement_with_same_visible_time() {
        use std::time::{Duration, UNIX_EPOCH};
        let initial = ShotStamp { len: 12, modified: UNIX_EPOCH + Duration::from_secs(2),
            created: Some(UNIX_EPOCH),
            #[cfg(unix)]
            inode: (1, 2, 3, 4),
        };
        let changed = ShotStamp { len: 13, ..initial };
        let replaced = ShotStamp { created: Some(UNIX_EPOCH + Duration::from_secs(1)),
            #[cfg(unix)]
            inode: (1, 5, 3, 4),
            ..initial };
        assert!(same_shot(Some(initial), Some(initial)));
        assert!(!same_shot(Some(initial), Some(changed)));
        assert!(!same_shot(Some(initial), Some(replaced)));
        assert!(!same_shot(Some(initial), None));
        assert!(!same_shot(None, None));
        let a = egui::Id::new((42u32, base().join("42/same.jpg"), Some(initial)));
        let b = egui::Id::new((43u32, base().join("43/same.jpg"), Some(initial)));
        let c = egui::Id::new((42u32, base().join("42/same.jpg"), Some(replaced)));
        assert_ne!(a, b);
        assert_ne!(a, c);

        // Same path, visible second, and byte count are not sufficient to
        // enter the existing deletion backend. Use an inert submit closure.
        let mut submitted = 0;
        for observed in [None, Some(changed), Some(replaced)] {
            assert_eq!(submit_if_same_shot(initial, observed, || { submitted += 1; true }), None);
        }
        assert_eq!(submitted, 0);
        assert_eq!(submit_if_same_shot(initial, Some(initial), || { submitted += 1; true }), Some(true));
        assert_eq!(submitted, 1);
    }

    #[test]
    fn w52_screenshot_delete_receipt_is_one_shot_and_rejects_replaced_scope_or_stamp() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let initial = fixture_shot();
        let replacement = ShotStamp {
            // Name, display seconds and length stay the same, but identity differs.
            created: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            #[cfg(unix)]
            inode: (1, 8, 3, 4),
            ..initial.stamp
        };
        let root = base();
        let scope = Scope::new(Some(7), &root, false);
        let row = ShotEntry {
            app_id: 42, name: "synthetic.png".into(), path: initial.path.clone(),
            modified: 0, stamp: Some(initial.stamp), kind: MediaKind::Screenshot,
        };
        let review = ShotDeleteReview {
            source: initial.clone(), name: row.name.clone(), scope: scope.clone(),
            generation: 11, view_epoch: 7, filter_app: None, filter_kind: None,
            opened_frame: 20, thumbnail: None,
        };
        let make = || {
            let mut gallery = Screenshots::new(rt.handle().clone(), egui::Context::default());
            gallery.root = root.clone();
            gallery.scope = Some(scope.clone());
            gallery.generation = review.generation;
            gallery.view_epoch = Some(review.view_epoch);
            gallery.shots = vec![row.clone()];
            gallery.confirm_delete = Some(review.clone());
            gallery
        };

        // Replaced between the displayed receipt and the immediate reopen.
        // The pure admission path must consume, but never call a delete.
        let mut gallery = make();
        let armed = gallery.take_delete_review(&review).unwrap();
        assert!(gallery.confirm_delete.is_none());
        assert_eq!(submit_if_same_shot(armed.source.stamp, Some(replacement),
            || panic!("replacement would be deleted")), None::<()>);
        assert!(gallery.take_delete_review(&review).is_none());
        // The exact original identity is admitted once.
        let mut gallery = make();
        let armed = gallery.take_delete_review(&review).unwrap();
        assert_eq!(submit_if_same_shot(armed.source.stamp, Some(initial.stamp), || "synthetic dispatch"),
            Some("synthetic dispatch"));
        assert!(gallery.take_delete_review(&review).is_none());

        // Replaced in the list, absent/duplicate row, scope, owner, epoch,
        // generation, or filter all revoke the ticket before any I/O.
        for invalidate in 0..10 {
            let mut gallery = make();
            match invalidate {
                0 => gallery.shots[0].stamp = Some(replacement),
                1 => gallery.shots[0].stamp = None,
                2 => gallery.shots.clear(),
                3 => gallery.shots.push(row.clone()),
                4 => gallery.scope = Some(Scope::new(Some(7), &root, true)),
                5 => gallery.scope = Some(Scope::new(Some(19), &root, false)),
                6 => gallery.generation += 1,
                7 => gallery.view_epoch = Some(8),
                8 => gallery.filter_app = Some(42), // still visible, but changed review context
                9 => gallery.filter_kind = Some(MediaKind::Screenshot),
                _ => unreachable!(),
            }
            assert!(gallery.take_delete_review(&review).is_none(), "stale review variant {invalidate}");
            assert!(gallery.confirm_delete.is_none());
        }

        let mut gallery = make();
        let mut another = review.clone();
        another.opened_frame += 1;
        gallery.confirm_delete = Some(another);
        assert!(gallery.take_delete_review(&review).is_none(), "old modal cannot submit newer receipt");
        assert!(gallery.confirm_delete.is_none());

        let thumb = sibling_thumbnail_path(&initial.path).unwrap();
        assert_eq!(thumb, root.join("thumbnails/synthetic.png"));
        // The same pure stamp guard is used for a reviewed thumbnail;
        // no actual fixture paths are accessed in this test.
        assert_eq!(submit_if_same_shot(initial.stamp, None, || panic!("absent thumbnail")), None::<()>);
    }

    #[test]
    fn screenshots_manager_is_local_only_and_never_auto_uploads() {
        assert!(!client::ingame::AUTO_UPLOAD_SCREENSHOTS);
        assert!(!client::ingame::may_upload_screenshot(client::ingame::ScreenshotUploadPolicy::LocalOnly));
    }

    fn test_asymmetric_rgba(w: u32, h: u32) -> image::RgbaImage {
        image::RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([(x * 21 + 10) as u8, (y * 29 + 15) as u8, (x * 7 + y * 13 + 40) as u8, 255])
        })
    }

    fn encode_test_png(pixels: &image::RgbaImage, exif: Option<Vec<u8>>) -> Vec<u8> {
        use image::ImageEncoder as _;
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
        if let Some(chunk) = exif {
            encoder.set_exif_metadata(chunk).unwrap();
        }
        encoder
            .write_image(
                pixels.as_raw(),
                pixels.width(),
                pixels.height(),
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        bytes
    }

    fn test_focused_input(size: egui::Vec2, ppp: f32, events: Vec<egui::Event>) -> egui::RawInput {
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            focused: true,
            events,
            ..Default::default()
        };
        raw.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(ppp),
                focused: Some(true),
                minimized: Some(false),
                ..Default::default()
            },
        );
        raw
    }

    fn collect_painted_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn walk(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
                egui::Shape::Vec(rows) => rows.iter().for_each(|row| walk(row, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    fn find_painted_text_center(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<egui::Pos2> {
        fn walk(shape: &egui::Shape, needle: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text().contains(needle) => {
                    Some(text.visual_bounding_rect().center())
                }
                egui::Shape::Vec(rows) => rows.iter().find_map(|row| walk(row, needle)),
                _ => None,
            }
        }
        shapes.iter().find_map(|clipped| walk(&clipped.shape, needle))
    }

    fn setup_owned_viewer_fixture(
        rt: &tokio::runtime::Runtime,
        ctx: &egui::Context,
        png_bytes: &[u8],
    ) -> (
        tempfile::TempDir,
        PathBuf,
        client::State,
        local::LocalState,
        Screenshots,
        ShotDecodeLease,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        #[cfg(target_os = "linux")]
        let root = tmp.path().canonicalize().unwrap();
        #[cfg(not(target_os = "linux"))]
        let root = tmp.path().to_owned();
        let owner = 76561197960265729u64;
        let account = model::account_id(owner);
        let dir = root
            .join("userdata")
            .join(account.to_string())
            .join("760")
            .join("remote")
            .join("42")
            .join("screenshots");
        std::fs::create_dir_all(&dir).unwrap();
        let shot_path = dir.join("20261231120000_1.png");
        std::fs::write(&shot_path, png_bytes).unwrap();

        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.account = "tester".into();
        state.steam_id = owner;
        state.launch_epoch = 1;

        let mut local = local::LocalState::default();
        local.steam_root = root.clone();

        let stamp = Screenshots::current_stamp(&root, &shot_path).unwrap();
        let source = ShotSource { path: shot_path.clone(), stamp };
        let decoded_img = Screenshots::decode_file(std::fs::File::open(&shot_path).unwrap(), None).unwrap();
        let full_tex = ctx.load_texture("shot-full-test", decoded_img.clone(), TextureOptions::LINEAR);
        let thumb_tex = ctx.load_texture("shot-thumb-test", decoded_img, TextureOptions::LINEAR);

        let mut gallery = Screenshots::new(rt.handle().clone(), ctx.clone());
        gallery.root = root.clone();
        gallery.scope = Some(Scope::new(Some(owner), &root, false));
        gallery.view_epoch = Some(state.launch_epoch);
        gallery.shots = vec![ShotEntry {
            app_id: 42,
            name: "20261231120000_1.png".into(),
            path: shot_path.clone(),
            modified: 100,
            stamp: Some(stamp),
            kind: MediaKind::Screenshot,
        }];
        gallery.put_thumb(source.clone(), Some(thumb_tex));
        gallery.viewer = Some(shot_path.clone());
        gallery.viewer_tex = Some((shot_path.clone(), full_tex));
        let lease = gallery.next_lease(source);
        gallery.viewer_decoded = Some(lease.clone());

        (tmp, shot_path, state, local, gallery, lease)
    }

    #[test]
    fn m34y_crop_review_presentation_never_uses_hidden_or_discarded_frames() {
        let mut shown = None;
        observe_crop_review_presentation(&mut shown, 10, true, true);
        assert_eq!(shown, None);
        observe_crop_review_presentation(&mut shown, 10, false, false);
        assert_eq!(shown, None);
        observe_crop_review_presentation(&mut shown, 11, true, false);
        assert_eq!(shown, Some(11));
        assert!(!shown.is_some_and(|seen| 11 > seen), "first visible frame cannot authorize itself");
        observe_crop_review_presentation(&mut shown, 12, true, false);
        assert_eq!(shown, Some(11), "independent visible frame preserves the real first presentation");
        observe_crop_review_presentation(&mut shown, 13, false, true);
        assert_eq!(shown, Some(11), "discarded layout is not an observation");
        observe_crop_review_presentation(&mut shown, 13, false, false);
        assert_eq!(shown, None, "actual invisible review retires the presentation");
        observe_crop_review_presentation(&mut shown, 14, true, false);
        assert_eq!(shown, Some(14));
        assert!(!shown.is_some_and(|seen| 14 > seen), "return needs a new independent frame");
    }

    #[test]
    fn w53_m29yu_desktop_crop_entry_hidden_and_rejected_for_shared_or_undecoded_viewer() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let png = encode_test_png(&test_asymmetric_rgba(12, 8), None);
        let (_tmp, shot_path, state, local, mut gallery, lease) =
            setup_owned_viewer_fixture(&rt, &ctx, &png);
        let theme = ui::Theme::default();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let mut registry = extensions::Registry::default();
        let screen = vec2(960.0, 720.0);

        // 1. Owned decoded screenshot exposes Crop in the lightbox.
        {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(gallery.can_begin_crop_copy(&ext_ctx));
        }
        // egui Area's first sizing paint is invisible; run the actual neutral
        // lightbox layout before asserting that the decoded button is painted.
        let mut sizing_out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut sizing_out);
        assert!(gallery.viewer.is_some() && gallery.crop_ui.is_none());
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);
        assert!(
            collect_painted_texts(&out.shapes)
                .iter()
                .any(|text| text.contains(t!("Crop screenshot"))),
            "owned decoded lightbox must expose Crop screenshot button"
        );

        // 2. Undecoded state (viewer_decoded == None) hides Crop and rejects begin_crop_copy.
        gallery.viewer_decoded = None;
        {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(!gallery.can_begin_crop_copy(&ext_ctx));
            assert_eq!(gallery.begin_crop_copy(&ext_ctx).err(), Some(crop::CropError::Stale));
        }
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);
        let texts = collect_painted_texts(&out.shapes);
        assert!(texts.iter().any(|text| text.contains(t!("Close"))));
        assert!(
            !texts.iter().any(|text| text.contains(t!("Crop screenshot"))),
            "undecoded viewer must hide Crop screenshot button"
        );

        // 3. Shared read-only scope hides Crop and rejects begin_crop_copy even if decoded.
        gallery.viewer_decoded = Some(lease.clone());
        gallery.scope = Some(Scope::new(Some(state.steam_id), &local.steam_root, true));
        {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(!gallery.can_begin_crop_copy(&ext_ctx));
            assert_eq!(gallery.begin_crop_copy(&ext_ctx).err(), Some(crop::CropError::Stale));
        }
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);
        let texts = collect_painted_texts(&out.shapes);
        assert!(texts.iter().any(|text| text.contains(t!("Close"))));
        assert!(
            !texts.iter().any(|text| text.contains(t!("Crop screenshot"))),
            "shared read-only album must never expose Crop screenshot button"
        );

        // 4. Delete confirmation active or non-screenshot clip also rejects crop entry.
        gallery.scope = Some(Scope::new(Some(state.steam_id), &local.steam_root, false));
        gallery.viewer = Some(shot_path.clone());
        gallery.viewer_decoded = Some(lease.clone());
        gallery.shots[0].kind = MediaKind::Clip;
        {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(!gallery.can_begin_crop_copy(&ext_ctx));
            assert_eq!(gallery.begin_crop_copy(&ext_ctx).err(), Some(crop::CropError::Stale));
        }
        gallery.shots[0].kind = MediaKind::Screenshot;
        gallery.confirm_delete = gallery.begin_delete(&gallery.shots[0], 1);
        assert!(gallery.confirm_delete.is_some());
        {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(!gallery.can_begin_crop_copy(&ext_ctx));
            assert_eq!(gallery.begin_crop_copy(&ext_ctx).err(), Some(crop::CropError::Stale));
        }
    }

    #[test]
    fn w53_m29yu_desktop_crop_edit_review_confirm_requires_independent_frame_and_never_auto_uploads() {
        // Geometry checks: drag mapping at fractional scale, edge fine-tuning, and full reset.
        for scale in [1.0f32, 1.25, 1.42, 1.5] {
            let stage = Rect::from_min_size(egui::pos2(24.0, 32.0), vec2(320.0, 200.0) * scale);
            let canvas = fit_crop_canvas(stage, (1200, 600)).unwrap();
            assert!(crop_rect_from_drag((1200, 600), canvas, stage.left_top(), canvas.center()).is_none());
            let start = canvas.min + vec2(canvas.width() * 0.25, canvas.height() * 0.25);
            let end = canvas.min + vec2(canvas.width() * 0.75, canvas.height() * 0.75);
            let dragged = crop_rect_from_drag((1200, 600), canvas, start, end).unwrap();
            assert_eq!(Some(dragged), crop_rect_from_drag((1200, 600), canvas, end, start));
            assert!(dragged.x.abs_diff(300) <= 1 && dragged.y.abs_diff(150) <= 1);
            assert!(dragged.width.abs_diff(600) <= 2 && dragged.height.abs_diff(300) <= 2);
            let screen_box = crop_screen_rect((1200, 600), dragged, canvas);
            assert!(canvas.contains_rect(screen_box));
        }
        let mut r = full_crop_rect((12, 8));
        r = nudge_crop_rect((12, 8), r, CropEdge::Left, 100);
        r = nudge_crop_rect((12, 8), r, CropEdge::Top, 100);
        r = nudge_crop_rect((12, 8), r, CropEdge::Right, -100);
        r = nudge_crop_rect((12, 8), r, CropEdge::Bottom, -100);
        assert_eq!(r, crop::CropRect { x: 11, y: 7, width: 1, height: 1 });
        r = full_crop_rect((12, 8));
        assert_eq!(r, crop::CropRect { x: 0, y: 0, width: 12, height: 8 });

        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let raw = test_asymmetric_rgba(12, 8);
        let png = encode_test_png(&raw, None);
        let (_tmp, shot_path, state, local, mut gallery, _lease) =
            setup_owned_viewer_fixture(&rt, &ctx, &png);
        let theme = ui::Theme::default();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let mut registry = extensions::Registry::default();
        let screen = vec2(960.0, 720.0);

        // Warm up frame so modal layout settles and cumulative_frame_nr >= 1.
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);

        // Service-level same-frame confirm MUST be rejected with CropError::Stale.
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |_ui| {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            #[cfg(target_os = "linux")]
            let draft = gallery.begin_crop_copy(&ext_ctx).unwrap();
            #[cfg(not(target_os = "linux"))]
            let draft = gallery.test_draft_for_current_viewer(&ext_ctx, raw.clone()).unwrap();
            let selection = crop::CropRect { x: 2, y: 1, width: 6, height: 5 };
            let review = gallery.review_crop_copy(&ext_ctx, draft, selection).unwrap();
            assert_eq!(review.dimensions(), (6, 5));
            assert_eq!(
                gallery.confirm_crop_copy(&ext_ctx, review, true),
                Err(crop::CropError::Stale),
                "confirming on the exact same frame as review_crop_copy must fail"
            );
        });
        textures.finish(&mut out);

        // Enter Editing UI, verify real source dimensions + service preview texture upload.
        {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            #[cfg(target_os = "linux")]
            let draft = gallery.begin_crop_copy(&ext_ctx).unwrap();
            #[cfg(not(target_os = "linux"))]
            let draft = gallery.test_draft_for_current_viewer(&ext_ctx, raw.clone()).unwrap();
            gallery.start_crop_ui_from_draft(&ctx, draft, None).unwrap();
        }
        let target_rect = crop::CropRect { x: 2, y: 1, width: 6, height: 5 };
        if let Some(CropUi::Editing { draft, rect, preview_tex, preview_rect, .. }) = &mut gallery.crop_ui {
            *rect = target_rect;
            refresh_edit_preview(&ctx, gallery.crop_ticket, draft, *rect, preview_tex, preview_rect);
            assert_eq!(*preview_rect, target_rect);
        } else {
            panic!("expected Editing state");
        }
        let edit_preview_id = match &gallery.crop_ui {
            Some(CropUi::Editing { preview_tex, .. }) => preview_tex.id(),
            _ => unreachable!(),
        };
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.with_frame(&mut out, |frame, output| {
            let texts = collect_painted_texts(&output.shapes);
            assert!(texts.iter().any(|s| s.contains("12×8 px")), "source dims must be shown");
            assert!(texts.iter().any(|s| s.contains("6×5 px")), "selection dims must be shown");
            assert!(texts.iter().any(|s| s.contains(t!("Reset"))));
            assert!(texts.iter().any(|s| s.contains(t!("Preview"))));
            let uploaded = frame.image(edit_preview_id).expect("service preview texture must be resident");
            assert_eq!(uploaded.size, [6, 5]);
        });

        // Settle Editing modal position before clicking the icon-prefixed Preview button.
        let mut settled_edit_out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut settled_edit_out);
        let preview_button_label = format!("{}  {}", icons::EYE, t!("Preview"));
        let preview_pos = find_painted_text_center(&settled_edit_out.shapes, &preview_button_label)
            .expect("Preview button must be painted");
        let press = |pos| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let release = |pos| vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }];
        for events in [press(preview_pos), release(preview_pos)] {
            let mut out = ctx.run_ui(test_focused_input(screen, 1.0, events), |ui| {
                let mut actions = Vec::new();
                let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                gallery.page("screenshots", ui, &mut ext_ctx);
            });
            textures.finish(&mut out);
        }
        assert!(matches!(gallery.crop_ui, Some(CropUi::Reviewing { shown_frame: None, .. })));

        // First frame displaying the frozen review marks shown_frame; second settles modal position.
        let mut first_review_out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut first_review_out);
        assert!(matches!(gallery.crop_ui, Some(CropUi::Reviewing { shown_frame: Some(_), .. })));
        let mut settled_review_out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut settled_review_out);
        let save_button_label = format!("{}  {}", icons::CHECK, t!("Save cropped copy"));
        let save_pos = find_painted_text_center(&settled_review_out.shapes, &save_button_label)
            .expect("Save cropped copy button must be painted in review state");

        // Even a direct press+release on the first-shown frame (shown_frame reset to None) is blocked.
        if let Some(CropUi::Reviewing { shown_frame, .. }) = &mut gallery.crop_ui {
            *shown_frame = None;
        }
        let mut blocked_actions = Vec::new();
        let mut blocked_out = ctx.run_ui(
            test_focused_input(screen, 1.0, [press(save_pos), release(save_pos)].concat()),
            |ui| {
                let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut blocked_actions);
                gallery.page("screenshots", ui, &mut ext_ctx);
            },
        );
        textures.finish(&mut blocked_out);
        assert!(
            matches!(gallery.crop_ui, Some(CropUi::Reviewing { shown_frame: Some(_), .. })),
            "Save button must stay disabled on the first frame the frozen review is shown"
        );
        assert!(blocked_actions.is_empty());

        // egui hit-tests the preceding widget registry; the first shown
        // frame had a DISABLED Save. Repaint the now-enabled real control
        // neutrally before sending the new independent contact.
        let ticket_before_save = gallery.crop_ticket;
        let mut ready_actions = Vec::new();
        let mut ready_out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut ready_actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut ready_out);
        assert!(ready_actions.is_empty());
        let ready_pos = find_painted_text_center(&ready_out.shapes, &save_button_label)
            .expect("independently enabled Save must be painted");
        let mut stale_actions = Vec::new();
        let mut stale_out = ctx.run_ui(test_focused_input(screen, 1.0, release(ready_pos)), |ui| {
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut stale_actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut stale_out);
        assert!(stale_actions.is_empty());
        assert!(matches!(gallery.crop_ui, Some(CropUi::Reviewing { .. })));
        assert_eq!(gallery.crop_ticket, ticket_before_save);
        let ready_pos = find_painted_text_center(&stale_out.shapes, &save_button_label)
            .expect("stale release must leave the actual review button intact");

        // Independent subsequent press and release on the current registration.
        let mut save_actions = Vec::new();
        for events in [press(ready_pos), release(ready_pos)] {
            let mut out = ctx.run_ui(test_focused_input(screen, 1.0, events), |ui| {
                let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut save_actions);
                gallery.page("screenshots", ui, &mut ext_ctx);
            });
            textures.finish(&mut out);
        }
        assert!(gallery.crop_ui.is_none());
        assert_ne!(gallery.crop_ticket, ticket_before_save);
        let toasts: Vec<String> = save_actions
            .iter()
            .filter_map(|a| match a {
                extensions::Action::Toast(msg) => Some(msg.clone()),
                _ => None,
            })
            .collect();
        #[cfg(target_os = "linux")]
        {
            assert!(toasts.iter().any(|msg| msg == t!("Cropped copy saved")), "toasts: {toasts:?}");
            assert_eq!(std::fs::read(&shot_path).unwrap(), png, "original screenshot must remain untouched");
            assert_eq!(gallery.shots.len(), 2, "gallery must refresh to include the saved copy");
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &shot_path;
            assert!(
                toasts.iter().any(|msg| msg == t!("Crop copy is temporarily unavailable.")),
                "independent frame confirm must pass fresh_affirmative (not Stale), got: {toasts:?}"
            );
        }

        // Local crop save must never emit any network/upload command or enable auto-upload.
        assert!(cmd_rx.try_recv().is_err(), "local crop save must never trigger upload commands");
        assert!(!client::ingame::AUTO_UPLOAD_SCREENSHOTS);
        assert!(!client::ingame::may_upload_screenshot(client::ingame::ScreenshotUploadPolicy::LocalOnly));
    }

    #[test]
    fn w53_m30h_desktop_crop_tap_and_stale_release_keep_reviewed_pixels() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        fn texture_rect(shape: &egui::Shape, id: egui::TextureId) -> Option<Rect> {
            match shape {
                egui::Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| b.fill_texture_id == id) => Some(r.rect),
                // Painter::image in the pinned epaint produces a real mesh
                // quad, not necessarily a Rect brush. Verify the actual
                // texture match, valid full source UV coverage and bounds.
                egui::Shape::Mesh(mesh) if mesh.texture_id == id => {
                    assert!(mesh.is_valid() && !mesh.indices.is_empty() && !mesh.vertices.is_empty());
                    let mut uv = Rect::NOTHING;
                    for v in &mesh.vertices { uv.extend_with(v.uv); }
                    assert_eq!(uv, Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)));
                    let bounds = mesh.calc_bounds();
                    assert!(bounds.is_finite() && bounds.is_positive());
                    Some(bounds)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| texture_rect(shape, id)),
                _ => None,
            }
        }
        let mouse = |pos, pressed| Event::PointerButton { pos, pressed,
            button: PointerButton::Primary, modifiers: Modifiers::NONE };
        let touch = |id, phase, pos| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
        };
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        fn assert_raster(actual: &egui::ColorImage, expected: &image::RgbaImage) {
            assert_eq!(actual.size, [expected.width() as usize, expected.height() as usize]);
            assert_eq!(actual.pixels.len(), expected.pixels().len());
            for (index, (actual, expected)) in actual.pixels.iter().zip(expected.pixels()).enumerate() {
                let [r, g, b, a] = expected.0;
                assert_eq!(*actual, Color32::from_rgba_unmultiplied(r, g, b, a),
                    "unexpected texture pixel at index {index}");
            }
        }

        fn assert_crop_raster(actual: &egui::ColorImage, raw: &image::RgbaImage, rect: crop::CropRect) {
            assert!(rect.width > 0 && rect.height > 0);
            assert!(rect.x + rect.width <= raw.width() && rect.y + rect.height <= raw.height());
            // Independently take the selected pixels before thumbnailing. Do
            // not use the draft/review preview under test as its own oracle.
            let cropped = image::RgbaImage::from_fn(rect.width, rect.height, |x, y| {
                *raw.get_pixel(rect.x + x, rect.y + y)
            });
            let longest = u64::from(rect.width.max(rect.height));
            if longest <= 640 {
                assert_raster(actual, &cropped);
            } else {
                let scaled = |dim| ((u64::from(dim) * 640 + longest / 2) / longest).max(1) as u32;
                let expected = image::imageops::thumbnail(&cropped, scaled(rect.width), scaled(rect.height));
                assert_raster(actual, &expected);
            }
        }

        let raw = test_asymmetric_rgba(1200, 600);
        // The painted source is capped at 640 pixels on its long side,
        // while drag/review coordinates must still refer to the 1200×600 file.
        let source_raster = image::imageops::thumbnail(&raw, 640, 320);
        let png = encode_test_png(&raw, None);
        let prior = crop::CropRect { x: 302, y: 149, width: 600, height: 300 };
        let theme = ui::Theme::default();
        struct LanguageGuard(i18n::Lang);
        impl Drop for LanguageGuard {
            fn drop(&mut self) { i18n::set_language(self.0); }
        }
        let _lang = LanguageGuard(i18n::language());
        for (locale, ppp, screen) in [
            (i18n::Lang::English, 1.0, vec2(1310.0, 768.0)),
            (i18n::Lang::SimplifiedChinese, 1.42, vec2(830.0, 455.0)),
            (i18n::Lang::English, 1.5, vec2(960.0, 650.0)),
        ] {
            i18n::set_language(locale);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let (_tmp, path, state, local, mut gallery, _) =
                setup_owned_viewer_fixture(&rt, &ctx, &png);
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
            let client = client::Client::from_sender(cmd_tx);
            let mut registry = extensions::Registry::default();
            let page = |gallery: &mut Screenshots, input, registry: &mut extensions::Registry,
                        textures: &mut crate::test_textures::FrameTextures| {
                let mut actions = Vec::new();
                let mut output = ctx.run_ui(input, |ui| {
                    let mut ext = Ctx::new(&state, &local, &theme, 1.0, &client, registry, &mut actions);
                    gallery.page("screenshots", ui, &mut ext);
                });
                textures.with_frame(&mut output, |cache, output| {
                    assert!(actions.is_empty());
                    match gallery.crop_ui.as_ref() {
                        Some(CropUi::Editing { draft, source_tex, preview_tex, preview_rect, rect, drag, .. }) => {
                            assert_eq!(draft.dimensions(), (raw.width(), raw.height()));
                            let painted = output.shapes.iter().find_map(|shape| {
                                texture_rect(&shape.shape, source_tex.id()).map(|r| (r, r.intersect(shape.clip_rect)))
                            });
                            let source = cache.image(source_tex.id()).expect("rendered source pixels resident");
                            assert_raster(source, &source_raster);
                            let image = cache.image(preview_tex.id()).expect("production preview pixels resident");
                            // The live outline follows the drag; rasterizing
                            // the selection is deferred until it is released.
                            let expected_rect = drag.as_ref().map_or(*rect, |active| active.before);
                            assert_eq!(*preview_rect, expected_rect);
                            assert_crop_raster(image, &raw, expected_rect);
                            (painted, Some(*rect), output.shapes.clone())
                        }
                        Some(CropUi::Reviewing { review, preview_tex, .. }) => {
                            let image = cache.image(preview_tex.id()).expect("frozen preview pixels resident");
                            let rect = review.rect();
                            assert_eq!(review.dimensions(), (rect.width, rect.height));
                            assert_crop_raster(image, &raw, rect);
                            (None, Some(rect), output.shapes.clone())
                        }
                        _ => (None, None, output.shapes.clone()),
                    }
                })
            };
            let input = |events| test_focused_input(screen, ppp, events);
            page(&mut gallery, input(vec![]), &mut registry, &mut textures);
            let start_edit = |gallery: &mut Screenshots, registry: &mut extensions::Registry| {
                let mut actions = Vec::new();
                let ext = Ctx::new(&state, &local, &theme, 1.0, &client, registry, &mut actions);
                #[cfg(target_os = "linux")]
                let draft = gallery.begin_crop_copy(&ext).unwrap();
                #[cfg(not(target_os = "linux"))]
                let draft = gallery.test_draft_for_current_viewer(&ext, raw.clone()).unwrap();
                gallery.start_crop_ui_from_draft(&ctx, draft, Some(prior)).unwrap();
            };
            start_edit(&mut gallery, &mut registry);
            page(&mut gallery, input(vec![]), &mut registry, &mut textures);
            let (painted, current, _) = page(&mut gallery, input(vec![]), &mut registry, &mut textures);
            let (canvas, hit) = painted.expect("visible gallery edit actually paints the crop source");
            assert!(hit.is_positive());
            assert_eq!(current, Some(prior));
            let inside = hit.center();
            let delta = vec2(1.0, -0.75);
            let outside = egui::pos2(hit.left() - 3.0, inside.y);
            let finish = canvas.right_bottom() + vec2(16.0, 14.0);
            for frames in [
                [vec![Event::PointerMoved(inside), mouse(inside, true)], vec![mouse(inside, false)]],
                [vec![touch(10, TouchPhase::Start, inside)],
                    vec![touch(10, TouchPhase::Move, inside + delta), touch(10, TouchPhase::End, inside + delta)]],
                [vec![Event::PointerMoved(outside), mouse(outside, true)],
                    vec![Event::PointerMoved(inside), mouse(inside, false)]],
                [vec![touch(11, TouchPhase::Start, inside)],
                    vec![touch(12, TouchPhase::End, finish), touch(11, TouchPhase::End, inside)]],
            ] {
                for events in frames {
                    let (_, actual, _) = page(&mut gallery, input(events), &mut registry, &mut textures);
                    assert_eq!(actual, Some(prior), "stale, outside and under-threshold input must not change crop");
                }
            }

            // A real drag changes preview pixels. Focus loss and an old Up in the
            // same batch restore the previous crop instead of arming review.
            page(&mut gallery, input(vec![Event::PointerMoved(inside), mouse(inside, true)]),
                &mut registry, &mut textures);
            let (_, changed, _) = page(&mut gallery, input(vec![Event::PointerMoved(finish)]),
                &mut registry, &mut textures);
            let changed = changed.expect("current gallery drag updates production preview");
            assert_ne!(changed, prior);
            assert_eq!(changed.x + changed.width, 1200);
            assert_eq!(changed.y + changed.height, 600);
            let mut blurred = input(vec![mouse(finish, false), Event::WindowFocused(false)]);
            blurred.focused = false;
            blurred.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().focused = Some(false);
            let (_, after_blur, _) = page(&mut gallery, blurred, &mut registry, &mut textures);
            assert_eq!(after_blur, Some(prior));
            let (_, _, shapes) = page(&mut gallery, input(vec![]), &mut registry, &mut textures);
            let preview = find_painted_text_center(&shapes, &format!("{}  {}", icons::EYE, t!("Preview")))
                .expect("gallery review entry rendered");
            page(&mut gallery, input(vec![Event::PointerMoved(preview), mouse(preview, true)]),
                &mut registry, &mut textures);
            page(&mut gallery, input(vec![mouse(preview, false)]), &mut registry, &mut textures);
            assert!(matches!(gallery.crop_ui, Some(CropUi::Reviewing { shown_frame: None, .. })));
            let (_, reviewed, _) = page(&mut gallery, input(vec![]), &mut registry, &mut textures);
            assert_eq!(reviewed, Some(prior));
            let (_, still_reviewed, _shapes) =
                page(&mut gallery, input(vec![mouse(finish, false)]), &mut registry, &mut textures);
            assert_eq!(still_reviewed, Some(prior));
            assert!(matches!(gallery.crop_ui, Some(CropUi::Reviewing { .. })));
            #[cfg(target_os = "linux")]
            {
                let adjust = find_painted_text_center(&_shapes, &format!("{}  {}", icons::SLIDERS, t!("Adjust")))
                    .expect("frozen gallery review adjust entry rendered");
                page(&mut gallery, input(vec![Event::PointerMoved(adjust), mouse(adjust, true)]),
                    &mut registry, &mut textures);
                page(&mut gallery, input(vec![mouse(adjust, false)]), &mut registry, &mut textures);
            }
            #[cfg(not(target_os = "linux"))]
            start_edit(&mut gallery, &mut registry); // backend opening a fresh draft is Linux-only
            assert!(matches!(gallery.crop_ui, Some(CropUi::Editing { drag: None, .. })));
            let (_, adjusted, _) = page(&mut gallery, input(vec![mouse(finish, false)]), &mut registry, &mut textures);
            assert_eq!(adjusted, Some(prior));
            let (adjusted_paint, _, _) = page(&mut gallery, input(vec![]), &mut registry, &mut textures);
            let (adjusted_canvas, adjusted_hit) = adjusted_paint.expect("rebound editor paints a new surface");
            let fresh_start = egui::pos2(adjusted_hit.left() + adjusted_hit.width() * 0.15, adjusted_hit.center().y);
            let fresh_end = adjusted_canvas.right_bottom() + vec2(16.0, 14.0);
            page(&mut gallery, input(vec![Event::PointerMoved(fresh_start), mouse(fresh_start, true)]),
                &mut registry, &mut textures);
            let (_, live, _) = page(&mut gallery, input(vec![Event::PointerMoved(fresh_end)]),
                &mut registry, &mut textures);
            let live = live.expect("rebound editor accepts a fresh drag");
            assert_ne!(live, prior);
            assert!(live.width > 640, "fresh selection must exercise bounded preview pixels");
            assert_eq!((live.x + live.width, live.y + live.height), (1200, 600));
            let (_, released, _) = page(&mut gallery, input(vec![mouse(fresh_end, false)]),
                &mut registry, &mut textures);
            assert_eq!(released, Some(live), "fresh release refreshes the selected raster");
            assert!(matches!(gallery.crop_ui, Some(CropUi::Editing { drag: None, .. })));

            page(&mut gallery, input(vec![Event::PointerMoved(fresh_start), mouse(fresh_start, true)]),
                &mut registry, &mut textures);
            let raw_changed = test_focused_input(screen, ppp + 0.15, vec![mouse(fresh_end, false)]);
            let (_, after_dpi, _) = page(&mut gallery, raw_changed, &mut registry, &mut textures);
            assert_eq!(after_dpi, None, "existing layout guard must retire the pending crop");
            assert!(gallery.viewer.is_none());
            assert!(cmd_rx.try_recv().is_err(), "no upload or command may leave the crop UI");
            assert_eq!(std::fs::read(path).unwrap(), png, "the original file is unchanged");
        }
    }

    #[test]
    fn w53_m29yu_desktop_crop_cancel_on_close_filter_account_and_layout_change() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let raw = test_asymmetric_rgba(10, 6);
        let png = encode_test_png(&raw, None);
        let (_tmp, shot_path, state, local, mut gallery, _lease) =
            setup_owned_viewer_fixture(&rt, &ctx, &png);
        let theme = ui::Theme::default();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let mut registry = extensions::Registry::default();
        let screen = vec2(960.0, 720.0);

        let start_live_editing = |gallery: &mut Screenshots,
                                  state: &client::State,
                                  registry: &mut extensions::Registry| {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(state, &local, &theme, 1.0, &client, registry, &mut actions);
            #[cfg(target_os = "linux")]
            let draft = gallery.begin_crop_copy(&ext_ctx).unwrap();
            #[cfg(not(target_os = "linux"))]
            let draft = gallery.test_draft_for_current_viewer(&ext_ctx, raw.clone()).unwrap();
            gallery.start_crop_ui_from_draft(&ctx, draft, None).unwrap();
        };

        let make_live_review = |gallery: &mut Screenshots,
                                state: &client::State,
                                registry: &mut extensions::Registry| {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(state, &local, &theme, 1.0, &client, registry, &mut actions);
            #[cfg(target_os = "linux")]
            let draft = gallery.begin_crop_copy(&ext_ctx).unwrap();
            #[cfg(not(target_os = "linux"))]
            let draft = gallery.test_draft_for_current_viewer(&ext_ctx, raw.clone()).unwrap();
            let review = gallery
                .review_crop_copy(&ext_ctx, draft, crop::CropRect { x: 1, y: 1, width: 4, height: 4 })
                .unwrap();
            assert!(review.is_current(gallery, &ext_ctx));
            review
        };

        let restore_viewer = |gallery: &mut Screenshots, state: &client::State| {
            gallery.root = local.steam_root.clone();
            gallery.scope = Some(Scope::new(Some(state.steam_id), &local.steam_root, false));
            gallery.view_epoch = Some(state.launch_epoch);
            gallery.layout_stamp = None;
            gallery.confirm_delete = None;
            gallery.viewer_pending = None;
            gallery.viewer_err = None;
            gallery.filter_app = None;
            gallery.filter_kind = None;
            let stamp = Screenshots::current_stamp(&local.steam_root, &shot_path).unwrap();
            let source = ShotSource { path: shot_path.clone(), stamp };
            gallery.shots = vec![ShotEntry {
                app_id: 42,
                name: "20261231120000_1.png".into(),
                path: shot_path.clone(),
                modified: 100,
                stamp: Some(stamp),
                kind: MediaKind::Screenshot,
            }];
            let img = Screenshots::decode_file(std::fs::File::open(&shot_path).unwrap(), None).unwrap();
            let tex = ctx.load_texture("shot-full-restore", img, TextureOptions::LINEAR);
            gallery.put_thumb(source.clone(), Some(tex.clone()));
            gallery.viewer = Some(shot_path.clone());
            gallery.viewer_tex = Some((shot_path.clone(), tex));
            let fresh_lease = gallery.next_lease(source);
            gallery.viewer_decoded = Some(fresh_lease);
        };

        // run_ui can repeat its callback; each retained review is an owned, one-shot input.
        // 1. Closing lightbox clears crop_ui, bumps crop_ticket, and revokes a live CropReview.
        start_live_editing(&mut gallery, &state, &mut registry);
        let ticket_before = gallery.crop_ticket;
        gallery.close_viewer();
        assert!(gallery.crop_ui.is_none());
        assert!(gallery.viewer.is_none());
        assert_ne!(gallery.crop_ticket, ticket_before);

        restore_viewer(&mut gallery, &state);
        let mut held_review = Some(make_live_review(&mut gallery, &state, &mut registry));
        let mut stale_review_result = None;
        gallery.close_viewer();
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |_ui| {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            if let Some(held_review) = held_review.take() {
                let current = held_review.is_current(&gallery, &ext_ctx);
                let result = gallery.confirm_crop_copy(&ext_ctx, held_review, true);
                stale_review_result = Some((current, result));
            }
        });
        textures.finish(&mut out);
        let (current, result) = stale_review_result.expect("stale review must be exercised in this frame");
        assert!(!current);
        assert_eq!(result, Err(crop::CropError::Stale));

        // 2. Switching filter_kind invalidates active crop_ui & live review on next frame.
        restore_viewer(&mut gallery, &state);
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);
        start_live_editing(&mut gallery, &state, &mut registry);
        let ticket_before = gallery.crop_ticket;
        gallery.filter_kind = Some(MediaKind::Screenshot);
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);
        assert!(gallery.crop_ui.is_none());
        assert_ne!(gallery.crop_ticket, ticket_before);

        restore_viewer(&mut gallery, &state);
        let mut held_review = Some(make_live_review(&mut gallery, &state, &mut registry));
        let mut stale_review_result = None;
        gallery.filter_app = Some(42);
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |_ui| {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            if let Some(held_review) = held_review.take() {
                let current = held_review.is_current(&gallery, &ext_ctx);
                let result = gallery.confirm_crop_copy(&ext_ctx, held_review, true);
                stale_review_result = Some((current, result));
            }
        });
        textures.finish(&mut out);
        let (current, result) = stale_review_result.expect("stale review must be exercised in this frame");
        assert!(!current);
        assert_eq!(result, Err(crop::CropError::Stale));

        // 3. Layout/scale change closes viewer, clears crop_ui, bumps crop_ticket, and revokes review.
        restore_viewer(&mut gallery, &state);
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);
        start_live_editing(&mut gallery, &state, &mut registry);
        let ticket_before = gallery.crop_ticket;
        let mut out = ctx.run_ui(test_focused_input(vec2(720.0, 540.0), 1.5, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);
        assert!(gallery.crop_ui.is_none());
        assert!(gallery.viewer.is_none());
        assert_ne!(gallery.crop_ticket, ticket_before);

        restore_viewer(&mut gallery, &state);
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
        });
        textures.finish(&mut out);
        let mut held_review = Some(make_live_review(&mut gallery, &state, &mut registry));
        let mut stale_review_result = None;
        let mut out = ctx.run_ui(test_focused_input(vec2(680.0, 500.0), 1.25, vec![]), |ui| {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.page("screenshots", ui, &mut ext_ctx);
            if let Some(held_review) = held_review.take() {
                let current = held_review.is_current(&gallery, &ext_ctx);
                let result = gallery.confirm_crop_copy(&ext_ctx, held_review, true);
                stale_review_result = Some((current, result));
            }
        });
        textures.finish(&mut out);
        let (current, result) = stale_review_result.expect("stale review must be exercised in this frame");
        assert!(!current);
        assert_eq!(result, Err(crop::CropError::Stale));

        // 4. Account switch / LoggedOut event resets and invalidates active draft & live review.
        restore_viewer(&mut gallery, &state);
        start_live_editing(&mut gallery, &state, &mut registry);
        let ticket_before = gallery.crop_ticket;
        {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.on_event(&client::Event::LoggedOut { reason: String::new() }, &mut ext_ctx);
        }
        assert!(gallery.crop_ui.is_none());
        assert!(gallery.viewer.is_none());
        assert_ne!(gallery.crop_ticket, ticket_before);

        restore_viewer(&mut gallery, &state);
        let mut held_review = Some(make_live_review(&mut gallery, &state, &mut registry));
        let mut stale_review_result = None;
        {
            let mut actions = Vec::new();
            let mut ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            gallery.on_event(&client::Event::LoggedOut { reason: String::new() }, &mut ext_ctx);
        }
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |_ui| {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            if let Some(held_review) = held_review.take() {
                let current = held_review.is_current(&gallery, &ext_ctx);
                let result = gallery.confirm_crop_copy(&ext_ctx, held_review, true);
                stale_review_result = Some((current, result));
            }
        });
        textures.finish(&mut out);
        let (current, result) = stale_review_result.expect("stale review must be exercised in this frame");
        assert!(!current);
        assert_eq!(result, Err(crop::CropError::Stale));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w53_m29yu_desktop_crop_linux_exif_roundtrip_preserves_original_and_refreshes_gallery() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        // Raw 6x4 image with EXIF Orientation 6 (Rotate90 CW) -> upright 4x6.
        let mut raw = test_asymmetric_rgba(6, 4);
        raw.put_pixel(0, 0, image::Rgba([240, 20, 30, 255])); // raw TL -> upright TR (3, 0)
        raw.put_pixel(5, 0, image::Rgba([20, 230, 40, 255])); // raw TR -> upright BR (3, 5)
        raw.put_pixel(0, 3, image::Rgba([30, 40, 245, 255])); // raw BL -> upright TL (0, 0)
        raw.put_pixel(5, 3, image::Rgba([235, 210, 25, 255])); // raw BR -> upright BL (0, 5)
        let mut exif6 = Vec::with_capacity(26);
        exif6.extend_from_slice(&[0x49, 0x49, 0x2A, 0x00]);
        exif6.extend_from_slice(&8u32.to_le_bytes());
        exif6.extend_from_slice(&1u16.to_le_bytes());
        exif6.extend_from_slice(&0x0112u16.to_le_bytes());
        exif6.extend_from_slice(&3u16.to_le_bytes());
        exif6.extend_from_slice(&1u32.to_le_bytes());
        exif6.extend_from_slice(&6u16.to_le_bytes());
        exif6.extend_from_slice(&0u16.to_le_bytes());
        exif6.extend_from_slice(&0u32.to_le_bytes());
        let png = encode_test_png(&raw, Some(exif6));

        let (_tmp, shot_path, state, local, mut gallery, _lease) =
            setup_owned_viewer_fixture(&rt, &ctx, &png);
        let theme = ui::Theme::default();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let mut registry = extensions::Registry::default();
        let screen = vec2(960.0, 720.0);

        // Frame 1: begin_crop_copy reads EXIF-oriented (4, 6) raster, freezes review.
        let mut review_slot = None;
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |_ui| {
            let mut actions = Vec::new();
            let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let draft = gallery.begin_crop_copy(&ext_ctx).unwrap();
            assert_eq!(draft.dimensions(), (4, 6));
            let rect = crop::CropRect { x: 0, y: 0, width: 4, height: 4 };
            let review = gallery.review_crop_copy(&ext_ctx, draft, rect).unwrap();
            assert_eq!(review.dimensions(), (4, 4));
            review_slot = Some(review);
        });
        textures.finish(&mut out);

        // Frame 2 (independent focused frame): confirm_crop_copy saves verified PNG copy.
        let mut saved_copy = None;
        let mut out = ctx.run_ui(test_focused_input(screen, 1.0, vec![]), |_ui| {
            if let Some(review) = review_slot.take() {
                let mut actions = Vec::new();
                let ext_ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                saved_copy = Some(gallery.confirm_crop_copy(&ext_ctx, review, true));
            }
        });
        textures.finish(&mut out);
        let copy = saved_copy.expect("confirmed review must be exercised in this frame").unwrap();
        assert_eq!(copy.dimensions, (4, 4));
        assert_ne!(copy.path, shot_path);
        assert_eq!(copy.path.parent(), shot_path.parent());
        assert_eq!(std::fs::read(&shot_path).unwrap(), png, "original file bytes must stay unchanged");

        let decoded_copy = Screenshots::decode_file(std::fs::File::open(&copy.path).unwrap(), None).unwrap();
        assert_eq!(decoded_copy.size, [4, 4]);
        // Upright TL (0, 0) was raw BL (Blue); upright TR (3, 0) was raw TL (Red).
        assert_eq!(decoded_copy.pixels[0], Color32::from_rgba_unmultiplied(30, 40, 245, 255));
        assert_eq!(decoded_copy.pixels[3], Color32::from_rgba_unmultiplied(240, 20, 30, 255));

        gallery.refresh_after_delete_mismatch();
        assert_eq!(gallery.shots.len(), 2);
        assert!(gallery.shots.iter().any(|s| s.path == shot_path));
        assert!(gallery.shots.iter().any(|s| s.path == copy.path));
        assert!(cmd_rx.try_recv().is_err());
    }
}
