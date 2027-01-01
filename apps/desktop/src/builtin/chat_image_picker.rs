use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use client::ChatRecipient;
use egui::{Align, Id, Key, Layout, Ui, vec2};
use i18n::t;
use ui::{Theme, icons, widgets as w};

pub(super) const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

const MAX_IMAGE_DRAFTS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ImageDraftKey {
    recipient: ChatRecipient,
    viewport: egui::ViewportId,
}

/// UI-memory only. No old picker, proof, send edge, bytes or outgoing
/// attachment survives here; a fresh confirmation must be staged on return.
#[derive(Clone, Default)]
pub(super) struct ImageDrafts {
    account: (u64, u64),
    entries: std::collections::VecDeque<(ImageDraftKey, PathBuf)>,
}

impl ImageDrafts {
    fn access(&mut self, owner: u64, login: u64) -> bool {
        if self.account != (owner, login) {
            self.entries.clear();
            self.account = (owner, login);
        }
        owner != 0 && login != 0
    }

    fn replace(&mut self, key: ImageDraftKey, path: Option<PathBuf>) {
        self.entries.retain(|(entry, _)| *entry != key);
        if let Some(path) = path {
            if self.entries.len() >= MAX_IMAGE_DRAFTS {
                self.entries.pop_front();
            }
            self.entries.push_back((key, path));
        }
    }

    fn get(&self, key: ImageDraftKey) -> Option<PathBuf> {
        self.entries.iter().find(|(entry, _)| *entry == key).map(|(_, path)| path.clone())
    }
}

fn image_drafts_id() -> Id {
    Id::unique("chat-local-image-drafts")
}

pub(super) fn image_draft(ctx: &egui::Context, owner: u64, login: u64, recipient: ChatRecipient) -> Option<PathBuf> {
    let key = ImageDraftKey { recipient, viewport: ctx.viewport_id() };
    ctx.data_mut(|data| {
        let drafts = data.get_temp_mut_or_default::<ImageDrafts>(image_drafts_id());
        if !drafts.access(owner, login) { return None; }
        drafts.get(key)
    })
}

pub(super) fn replace_image_draft(ctx: &egui::Context, owner: u64, login: u64,
    recipient: ChatRecipient, path: Option<PathBuf>,
) {
    let key = ImageDraftKey { recipient, viewport: ctx.viewport_id() };
    ctx.data_mut(|data| {
        let drafts = data.get_temp_mut_or_default::<ImageDrafts>(image_drafts_id());
        if drafts.access(owner, login) { drafts.replace(key, path); }
    });
}


// Local, explicitly selected images only. Keep this separate from remote
// image caches and from the actor's outgoing command.
const MAX_REVIEW_BYTES: u64 = 30 * 1024 * 1024;
const MAX_REVIEW_DIM: u32 = 8192;
const MAX_REVIEW_ALLOC: u64 = 96 * 1024 * 1024;
const MAX_LOCAL_DECODES: usize = 2;
static ACTIVE_DECODES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: std::time::SystemTime,
}

fn file_stamp(meta: &std::fs::Metadata) -> Option<FileStamp> {
    (meta.is_file() && meta.len() > 0 && meta.len() <= MAX_REVIEW_BYTES).then_some(())?;
    Some(FileStamp { len: meta.len(), modified: meta.modified().ok()? })
}

fn decode_local_image(path: &Path) -> Option<(FileStamp, egui::ColorImage)> {
    use std::io::Read as _;
    use image::ImageDecoder as _;
    // Never walk a directory, follow a picker row that isn't selected, or
    // retain the source bytes in egui or a cache.
    let file = std::fs::File::open(path).ok()?;
    let stamp = file_stamp(&file.metadata().ok()?)?;
    let mut bytes = Vec::new();
    (&file).take(MAX_REVIEW_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != stamp.len || file_stamp(&file.metadata().ok()?) != Some(stamp) {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    if !matches!(reader.format(), Some(image::ImageFormat::Png | image::ImageFormat::Jpeg |
        image::ImageFormat::Gif | image::ImageFormat::WebP)) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_REVIEW_DIM);
    limits.max_image_height = Some(MAX_REVIEW_DIM);
    limits.max_alloc = Some(MAX_REVIEW_ALLOC);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    if image.width() == 0 || image.height() == 0 { return None; }
    // The review box is a ceiling. Resampling a smaller source can change
    // even solid, opaque pixels before they reach the texture.
    let thumb = if image.width() <= 320 && image.height() <= 240 {
        image.into_rgba8()
    } else {
        image.thumbnail(320, 240).into_rgba8()
    };
    if file_stamp(&std::fs::metadata(path).ok()?) != Some(stamp) { return None; }
    Some((stamp, egui::ColorImage::from_rgba_unmultiplied(
        [thumb.width() as usize, thumb.height() as usize], thumb.as_raw(),
    )))
}

type WorkResult = std::sync::Arc<std::sync::Mutex<Option<Option<(FileStamp, egui::ColorImage)>>>>;

struct DecodePermit;
impl DecodePermit {
    fn acquire() -> Option<Self> {
        use std::sync::atomic::Ordering;
        ACTIVE_DECODES.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |n| (n < MAX_LOCAL_DECODES).then_some(n + 1)).ok()?;
        Some(Self)
    }
}
impl Drop for DecodePermit {
    fn drop(&mut self) {
        ACTIVE_DECODES.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[derive(Clone)]
enum ReviewPixels {
    Waiting,
    Loading(WorkResult),
    Ready(FileStamp, egui::TextureHandle),
    Unavailable,
}

/// A visit-owned candidate. The only persistable part is the prior or initial
/// local path in ImageDrafts. Dropping a transaction retires its result sink
/// and texture; a worker for an earlier choice cannot populate a new review.
#[derive(Clone)]
pub(crate) struct LocalImageReview {
    owner: u64,
    login: u64,
    recipient: ChatRecipient,
    viewport: egui::ViewportId,
    path: PathBuf,
    prior: Option<PathBuf>,
    pixels: ReviewPixels,
    rolled_back: bool,
}

impl LocalImageReview {
    /// Caller must own the *current* conversation visit. Do not keep this
    /// object on navigation or use it to dispatch a command.
    pub(crate) fn stage(ctx: &egui::Context, owner: u64, login: u64,
        recipient: ChatRecipient, path: PathBuf) -> Self {
        let prior = image_draft(ctx, owner, login, recipient);
        if prior.is_none() {
            // Preserve the first local candidate on leaving a conversation,
            // but never replace an existing draft until explicit submission.
            replace_image_draft(ctx, owner, login, recipient, Some(path.clone()));
        }
        Self { owner, login, recipient, viewport: ctx.viewport_id(), path, prior,
            pixels: ReviewPixels::Waiting, rolled_back: false }
    }

    pub(crate) fn matches(&self, ctx: &egui::Context, owner: u64, login: u64,
        recipient: ChatRecipient, path: &Path) -> bool {
        self.owner == owner && self.login == login && self.recipient == recipient
            && self.viewport == ctx.viewport_id() && self.path == path
    }

    pub(crate) fn owns_path(&self, ctx: &egui::Context, path: &Path) -> bool {
        self.path == path && self.viewport == ctx.viewport_id()
            && self.owner != 0 && self.login != 0
            && ctx.data(|data| data.get_temp::<ImageDrafts>(image_drafts_id())
                .is_some_and(|drafts| drafts.account == (self.owner, self.login)))
    }

    pub(crate) fn poll(&mut self, ctx: &egui::Context) {
        if !self.owns_path(ctx, &self.path) { self.pixels = ReviewPixels::Unavailable; return; }
        if matches!(self.pixels, ReviewPixels::Waiting) {
            // Fail deterministically for stale rows and non-regular/oversize
            // paths without ever scheduling a decoder for them.
            if std::fs::metadata(&self.path).ok().and_then(|m| file_stamp(&m)).is_none() {
                self.pixels = ReviewPixels::Unavailable;
                return;
            }
            let Some(permit) = DecodePermit::acquire() else {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
                return;
            };
            let job: WorkResult = Default::default();
            let sink = std::sync::Arc::downgrade(&job);
            let path = self.path.clone();
            let wake = ctx.clone();
            let viewport = self.viewport;
            // Weak sink: no stale data/texture can be published into another
            // transaction even for a repeated selection of the same path.
            let thread = std::thread::Builder::new().name("chat-local-preview".into()).spawn(move || {
                let _permit = permit;
                if sink.strong_count() == 0 { return; }
                let result = std::panic::catch_unwind(|| decode_local_image(&path)).ok().flatten();
                if let Some(sink) = sink.upgrade() {
                    if let Ok(mut target) = sink.lock() { *target = Some(result); }
                    wake.request_repaint_of(viewport);
                }
            });
            self.pixels = if thread.is_ok() { ReviewPixels::Loading(job) } else { ReviewPixels::Unavailable };
        }
        let result = match &self.pixels {
            ReviewPixels::Loading(job) => job.lock().ok().and_then(|mut result| result.take()),
            _ => None,
        };
        if let Some(result) = result {
            self.pixels = match result {
                Some((stamp, image)) => ReviewPixels::Ready(stamp, ctx.load_texture(
                    "chat-local-image-preview", image, egui::TextureOptions::LINEAR)),
                None => ReviewPixels::Unavailable,
            };
            // Require a visible Ready frame before any enabled Send edge.
            ctx.request_repaint();
        }
    }

    pub(crate) fn texture(&self) -> Option<&egui::TextureHandle> {
        match &self.pixels { ReviewPixels::Ready(_, texture) => Some(texture), _ => None }
    }

    pub(crate) fn unavailable(&self) -> bool { matches!(self.pixels, ReviewPixels::Unavailable) }

    /// Recheck only on a fresh, explicit submit. The original actor still
    /// validates the actual bounded file read before it uploads anything.
    pub(crate) fn recheck(&mut self) -> bool {
        let valid = match &self.pixels {
            ReviewPixels::Ready(stamp, _) => std::fs::File::open(&self.path).ok()
                .and_then(|f| file_stamp(&f.metadata().ok()?)) == Some(*stamp),
            _ => false,
        };
        if !valid { self.pixels = ReviewPixels::Unavailable; }
        valid
    }

    /// Cancel/failure only retire the current candidate. Preserve a different
    /// prior path untouched; a stale path equal to the candidate must not be
    /// retained. Never overwrite a different current draft.
    pub(crate) fn rollback(&mut self, ctx: &egui::Context) {
        if self.rolled_back || self.viewport != ctx.viewport_id() { return; }
        self.rolled_back = true;
        let prior = self.prior.clone().filter(|prior| prior != &self.path
            || (!self.unavailable() && prior.is_file()));
        let key = ImageDraftKey { recipient: self.recipient, viewport: self.viewport };
        let account = (self.owner, self.login);
        ctx.data_mut(|data| {
            let drafts = data.get_temp_mut_or_default::<ImageDrafts>(image_drafts_id());
            if drafts.account == account && drafts.get(key).as_deref() == Some(self.path.as_path()) {
                drafts.replace(key, prior);
            }
        });
    }

    pub(crate) fn submitted(&mut self, ctx: &egui::Context) {
        if self.viewport == ctx.viewport_id() {
            let key = ImageDraftKey { recipient: self.recipient, viewport: self.viewport };
            let account = (self.owner, self.login);
            ctx.data_mut(|data| {
                let drafts = data.get_temp_mut_or_default::<ImageDrafts>(image_drafts_id());
                let current = drafts.get(key);
                if drafts.account == account &&
                    (current.as_deref() == Some(self.path.as_path()) || current == self.prior) {
                    drafts.replace(key, None);
                }
            });
        }
        self.rolled_back = true;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AttachmentSurface {
    Direct(Id),
    Group,
}

#[derive(Clone, Copy)]
pub(super) struct AttachmentPaint(AttachmentSurface, u64);

pub(super) fn review_error_id_for(viewport: egui::ViewportId) -> Id {
    Id::unique(("chat-image-review-error", viewport))
}

/// Call before borrowing `ctx.data` / `ctx.data_mut`; `viewport_id()` acquires
/// `egui::Context`'s `RwLock` read guard and must never be re-entered under a lock.
pub(super) fn review_error_id(ctx: &egui::Context) -> Id {
    review_error_id_for(ctx.viewport_id())
}

pub(super) fn clear_review_error(ctx: &egui::Context) {
    let error_id = review_error_id(ctx);
    ctx.data_mut(|data| data.remove::<Id>(error_id));
}

/// A direct composer may be replaced by a room (or another peer) without a
/// frame number gap. Retire the old modal separately from its local draft.
pub(super) fn observe_attachment_surface(ctx: &egui::Context, surface: AttachmentSurface) -> bool {
    let viewport = ctx.viewport_id();
    let key = Id::unique(("chat-attachment-surface", viewport));
    let error_key = review_error_id_for(viewport);
    let frame = ctx.cumulative_frame_nr_for(viewport);
    ctx.data_mut(|data| {
        let previous = data.get_temp::<AttachmentPaint>(key);
        let continuous = previous.is_some_and(|AttachmentPaint(old, seen)| {
            old == surface && (seen == frame || seen.checked_add(1) == Some(frame))
        });
        if !continuous {
            data.remove::<Id>(error_key);
            if let Some(AttachmentPaint(AttachmentSurface::Direct(id), _)) = previous {
                data.remove::<ImagePicker>(id.with("image-picker"));
                data.remove::<client::ChatAttachment>(id);
                data.remove::<u64>(id.with("selected-frame"));
                data.remove::<LocalImageReview>(id.with("local-image-review"));
            }
        }
        data.insert_temp(key, AttachmentPaint(surface, frame));
        continuous
    })
}

#[derive(Clone, Default)]
pub(super) struct ImagePicker {
    directory: PathBuf,
    address: String,
    entries: Vec<(bool, PathBuf)>,
    error: Option<String>,
}

enum PickerIntent {
    Address(PathBuf),
    Row { is_file: bool, path: PathBuf },
}

enum PickerTarget {
    Image(PathBuf),
    Folder(PathBuf),
    StaleFile,
}

impl PickerIntent {
    fn resolve(self, is_file: impl Fn(&Path) -> bool, is_dir: impl Fn(&Path) -> bool) -> PickerTarget {
        match self {
            Self::Address(path) if is_image(&path) => {
                if is_file(&path) {
                    PickerTarget::Image(path)
                } else if is_dir(&path) {
                    PickerTarget::Folder(path)
                } else {
                    PickerTarget::StaleFile
                }
            }
            Self::Row { is_file: true, path } if is_image(&path) && is_file(&path) => {
                PickerTarget::Image(path)
            }
            Self::Row { is_file: true, .. } => PickerTarget::StaleFile,
            Self::Address(path) | Self::Row { path, .. } => PickerTarget::Folder(path),
        }
    }
}

fn picker_path_key(path: &Path, is_file: bool) -> Id {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;

    // Hash the exact path and kind before egui can record the salt's Debug form.
    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    Id::new(HASHER.hash_one((path, is_file)))
}

fn picker_row(ui: &mut Ui, t: &Theme, picker: Id, path: &Path, is_file: bool) -> egui::Response {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let icon = if is_file { icons::IMAGE } else { icons::FOLDER };
    let label = w::text(format!("{icon}  {name}"), 13.0, t.text);
    let id = picker.with(("row", picker_path_key(path, is_file)));
    // An explicit child ID keeps the Button's actual interaction ID independent
    // of show_rows' auto-ID position, including after a directory refresh.
    ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
        ui.add(egui::Button::new(label).frame(false).truncate().min_size(vec2(0.0, 28.0)))
            .on_hover_text(name.as_ref())
    }).inner
}

pub(super) enum PickerOutcome {
    Pending(ImagePicker),
    Picked(PathBuf),
    Canceled,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PickerResult {
    Pending,
    Picked(PathBuf),
    Canceled,
}

fn picker_intent(
    cancel: bool,
    dismissed: bool,
    address: Option<PathBuf>,
    row: Option<(bool, PathBuf)>,
) -> Result<Option<PickerIntent>, ()> {
    if cancel || dismissed {
        return Err(());
    }
    // A text edit can lose focus when the user also clicks a row. If Enter
    // and a row activation arrive together, neither path is safe to assume.
    Ok(match (address, row) {
        (Some(path), None) => Some(PickerIntent::Address(path)),
        (None, Some((is_file, path))) => Some(PickerIntent::Row { is_file, path }),
        _ => None,
    })
}

impl ImagePicker {
    pub(super) fn new() -> Self {
        let directory = directories::UserDirs::new()
            .map(|dirs| {
                dirs.picture_dir()
                    .filter(|path| path.is_dir())
                    .unwrap_or_else(|| dirs.home_dir())
                    .to_path_buf()
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let mut picker = Self::default();
        picker.address = directory.to_string_lossy().into_owned();
        picker.open(directory);
        picker
    }

    fn open(&mut self, directory: PathBuf) {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                self.reject_directory_read(error.to_string());
                return;
            }
        };
        self.address = directory.to_string_lossy().into_owned();
        self.directory = directory;
        self.error = None;
        self.entries.clear();
        self.entries.extend(entries.flatten().filter_map(|entry| {
            let path = entry.path();
            let file_type = entry.file_type().ok()?;
            let is_dir = file_type.is_dir() || (file_type.is_symlink() && path.is_dir());
            (is_dir || (is_image(&path) && (file_type.is_file() || path.is_file())))
                .then_some((!is_dir, path))
        }));
        self.entries.sort_unstable();
    }

    fn reject_directory_read(&mut self, error: String) {
        // The retry address remains editable, but the previous directory's
        // rows must not be actionable under the failed address.
        self.entries.clear();
        self.error = Some(error);
    }

    pub(super) fn show(self, ui: &mut Ui, t: &Theme, id: Id) -> PickerResult {
        match self.draw(ui, t, id) {
            PickerOutcome::Pending(picker) => {
                ui.ctx().data_mut(|data| data.insert_temp(id, picker));
                PickerResult::Pending
            }
            PickerOutcome::Picked(path) => PickerResult::Picked(path),
            PickerOutcome::Canceled => PickerResult::Canceled,
        }
    }

    /// This variant lets a conversation own a picker directly. No temp-state
    /// key can outlive that conversation's visit or be borrowed by another.
    pub(super) fn draw(mut self, ui: &mut Ui, t: &Theme, id: Id) -> PickerOutcome {
        let ctx = ui.ctx();
        let size = ctx.content_rect().size();
        let mut cancel = false;
        let modal = w::modal(ctx, id).show(ctx, |ui| {
            ui.set_width((size.x - 72.0).clamp(160.0, 460.0));
            ui.label(w::text_bold(t!("Upload an image"), 18.0, t.text));
            let destination = ui
                .horizontal(|ui| {
                    let parent = self
                        .directory
                        .parent()
                        .filter(|path| !path.as_os_str().is_empty());
                    let up = ui
                        .add_enabled_ui(parent.is_some(), |ui| {
                            w::icon_button(ui, t, icons::CARET_UP, t!("Parent folder"), false, 0)
                                .clicked()
                        })
                        .inner;
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let open = w::button(ui, t, None, t!("Open"), w::Kind::Ghost, w::Size::Sm)
                            .clicked();
                        let address = ui.add(
                            egui::TextEdit::singleline(&mut self.address)
                                .hint_text(t!("Folder or image path"))
                                .desired_width(ui.available_width()),
                        );
                        if up {
                            parent.map(Path::to_path_buf)
                        } else if open
                            || (address.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                        {
                            Some(self.directory.join(self.address.trim()))
                        } else {
                            None
                        }
                    })
                    .inner
                })
                .inner;
            if let Some(error) = &self.error {
                ui.label(w::text(error, 13.0, t.text_dim));
            } else if self.entries.is_empty() {
                ui.label(w::text(t!("No images or folders"), 13.0, t.text_dim));
            }

            let selected = egui::ScrollArea::vertical()
                .id_salt(picker_path_key(&self.directory, false))
                .max_height((size.y - 180.0).clamp(60.0, 280.0))
                .show_rows(ui, 28.0, self.entries.len(), |ui, rows| {
                    let mut selected = None;
                    for (is_file, path) in &self.entries[rows] {
                        if picker_row(ui, t, id, path, *is_file).clicked() {
                            selected = Some((*is_file, path.clone()));
                        }
                    }
                    selected
                })
                .inner;
            cancel = w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked();
            if cancel { ui.close(); }
            (destination, selected)
        });
        // Always observe dismissal, even with a candidate from the address
        // field or a row. A cancel never returns a file or opens a directory.
        let dismissed = modal.should_close();
        let (destination, row) = modal.inner;
        let target = match picker_intent(cancel, dismissed, destination, row) {
            Err(()) => return PickerOutcome::Canceled,
            Ok(None) => return PickerOutcome::Pending(self),
            Ok(Some(intent)) => intent.resolve(Path::is_file, Path::is_dir),
        };
        match target {
            PickerTarget::Image(path) => PickerOutcome::Picked(path),
            PickerTarget::Folder(path) => {
                self.open(path);
                ctx.request_repaint();
                PickerOutcome::Pending(self)
            }
            PickerTarget::StaleFile => {
                // The directory snapshot is not a current claim that a file
                // still exists. Refresh the rows without staging an attachment.
                let retry_address = self.address.clone();
                self.open(self.directory.clone());
                self.address = retry_address;
                if self.error.is_none() {
                    self.error = Some(t!("Image is no longer available").to_string());
                }
                ctx.request_repaint();
                PickerOutcome::Pending(self)
            }
        }
    }
}

fn is_image(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        IMAGE_EXTENSIONS
            .iter()
            .any(|supported| supported.eq_ignore_ascii_case(ext))
    })
}


#[cfg(test)]
pub(super) fn local_texture_painted(output: &egui::FullOutput, texture: egui::TextureId) -> bool {
    fn has_brush(shape: &egui::Shape, id: egui::TextureId) -> bool {
        match shape {
            egui::Shape::Rect(rect) => rect.brush.as_ref().is_some_and(|brush| brush.fill_texture_id == id),
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| has_brush(shape, id)),
            _ => false,
        }
    }
    output.shapes.iter().any(|shape| has_brush(&shape.shape, texture))
}

#[cfg(test)]
pub(super) fn review_send_center(output: &egui::FullOutput) -> Option<egui::Pos2> {
    fn find(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
        match shape {
            egui::Shape::Text(text) if text.galley.job.text == label =>
                Some(text.galley.mesh_bounds.translate(text.pos.to_vec2()).center()),
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, label)),
            _ => None,
        }
    }
    let label = format!("{}  {}", icons::SEND, t!("Send"));
    output.shapes.iter().find_map(|shape| find(&shape.shape, &label))
}

#[cfg(test)]
pub(super) fn test_click(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
    vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
        pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
    }]
}
#[cfg(test)]
pub(super) fn test_key(key: Key, pressed: bool) -> egui::Event {
    egui::Event::Key { key, physical_key: None, pressed, repeat: false,
        modifiers: egui::Modifiers::NONE }
}

#[cfg(test)]
pub(super) fn assert_local_texture(
    ctx: &egui::Context, textures: &crate::test_textures::FrameTextures,
    output: &egui::FullOutput, texture: egui::TextureId, color: egui::Color32,
) {
    let resident = textures.image(texture).expect("selected local preview must have uploaded pixels");
    assert!(!resident.pixels.is_empty() && resident.pixels.iter().all(|pixel| *pixel == color));
    assert!(local_texture_painted(output, texture));
    assert!(ctx.tessellate(output.shapes.clone(), output.pixels_per_point).iter().any(|item|
        matches!(&item.primitive, egui::epaint::Primitive::Mesh(mesh)
            if mesh.texture_id == texture && !mesh.indices.is_empty())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_drafts_are_exact_bounded_and_clear_on_account_generation() {
        let mut drafts = ImageDrafts::default();
        let key = |recipient| ImageDraftKey { recipient, viewport: egui::ViewportId::ROOT };
        let a = key(ChatRecipient::Friend(2));
        let room = key(ChatRecipient::Group { group_id: 7, chat_id: 2 });
        let other_view = ImageDraftKey { viewport: egui::ViewportId::from_hash_of("detached"), ..a };
        let p = PathBuf::from("synthetic.png");

        assert!(drafts.access(1, 4));
        drafts.replace(a, Some(p.clone()));
        assert_eq!(drafts.get(a), Some(p.clone()));
        assert!(drafts.get(room).is_none());
        assert!(drafts.get(other_view).is_none());
        drafts.replace(room, Some(PathBuf::from("room.png")));
        drafts.replace(room, None);
        assert_eq!(drafts.get(a), Some(p.clone()));
        assert!(drafts.get(room).is_none());
        assert!(drafts.access(1, 5));
        assert!(drafts.get(a).is_none());
        assert!(drafts.access(1, 4));
        assert!(drafts.get(a).is_none());
        drafts.replace(a, Some(p.clone()));
        for id in 10..10 + MAX_IMAGE_DRAFTS as u64 {
            drafts.replace(key(ChatRecipient::Friend(id)), Some(p.clone()));
        }
        assert_eq!(drafts.entries.len(), MAX_IMAGE_DRAFTS);
        assert!(drafts.get(a).is_none());
        assert!(!drafts.access(0, 0));
        assert!(drafts.entries.is_empty());
    }

    #[test]
    fn local_review_preserves_native_pixels_and_bounds_larger_images() {
        let temp = tempfile::tempdir().unwrap();
        for (width, height) in [(16, 24), (24, 16), (320, 240), (1, 1)] {
            let path = temp.path().join(format!("small-{width}x{height}.png"));
            let source = image::RgbaImage::from_fn(width, height, |x, y| {
                image::Rgba([x as u8, y as u8, 201, if x == y { 128 } else { 255 }])
            });
            source.save(&path).unwrap();
            let (_, decoded) = decode_local_image(&path).expect("synthetic PNG");
            assert_eq!(decoded.size, [width as usize, height as usize]);
            for (pixel, source) in decoded.pixels.iter().zip(source.pixels()) {
                let [r, g, b, a] = source.0;
                assert_eq!(*pixel, egui::Color32::from_rgba_unmultiplied(r, g, b, a));
            }
        }
        for (width, height, expected) in [(640, 120, [320, 60]), (120, 480, [60, 240])] {
            let path = temp.path().join(format!("large-{width}x{height}.png"));
            image::RgbaImage::from_pixel(width, height, image::Rgba([4, 5, 6, 255]))
                .save(&path).unwrap();
            assert_eq!(decode_local_image(&path).unwrap().1.size, expected);
        }
    }

    #[test]
    fn local_review_scope_rollback_and_submit_recheck_do_not_reuse_prior_proof() {
        let ctx = egui::Context::default();
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("A.png");
        let b = temp.path().join("B.png");
        for path in [&a, &b] {
            image::RgbaImage::from_pixel(12, 8, image::Rgba([1, 2, 3, 255])).save(path).unwrap();
        }
        let peer = ChatRecipient::Friend(2);
        let alternate = ChatRecipient::Friend(3);
        let mut initial = LocalImageReview::stage(&ctx, 1, 4, peer, a.clone());
        assert!(initial.matches(&ctx, 1, 4, peer, &a));
        assert!(!initial.matches(&ctx, 1, 5, peer, &a));
        assert!(!initial.matches(&ctx, 1, 4, alternate, &a));
        initial.rollback(&ctx);
        assert!(image_draft(&ctx, 1, 4, peer).is_none());
        replace_image_draft(&ctx, 1, 4, peer, Some(a.clone()));
        let mut review = LocalImageReview::stage(&ctx, 1, 4, peer, b.clone());
        // Populate Ready through the actual bounded decoder and a real
        // texture upload, then change the selected source before recheck.
        let (stamp, image) = decode_local_image(&b).expect("valid synthetic B");
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |_| {
            review.pixels = ReviewPixels::Ready(stamp,
                ctx.load_texture("synthetic-local", image.clone(), egui::TextureOptions::LINEAR));
        });
        textures.finish(&mut out);
        std::fs::write(&b, b"changed after review").unwrap();
        assert!(!review.recheck());
        assert!(review.unavailable());
        review.rollback(&ctx);
        assert_eq!(image_draft(&ctx, 1, 4, peer), Some(a.clone()));
        let mut out = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut out);
        let mut stale = LocalImageReview::stage(&ctx, 1, 4, peer, a.clone());
        let other = egui::ViewportId::from_hash_of("other-local-review");
        let mut raw = egui::RawInput { viewport_id: other, ..Default::default() };
        raw.viewports.entry(other).or_default();
        let mut exact = true;
        let mut out = ctx.run_ui(raw, |ui| {
            exact = stale.matches(ui.ctx(), 1, 4, peer, &a);
            stale.rollback(ui.ctx()); // cannot mutate the root draft
        });
        textures.finish(&mut out);
        assert!(!exact);
        let mut out = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut out);
        assert_eq!(image_draft(&ctx, 1, 4, peer), Some(a.clone()));
        replace_image_draft(&ctx, 1, 5, peer, Some(b.clone()));
        stale.rollback(&ctx); // old login must not clear the new one
        assert_eq!(image_draft(&ctx, 1, 5, peer), Some(b.clone()));
        assert!(decode_local_image(&b).is_none());
    }

    #[test]
    fn same_pass_group_visit_retires_direct_review_but_keeps_local_draft() {
        let ctx = egui::Context::default();
        let id = Id::unique("synthetic-direct-attachment");
        let recipient = ChatRecipient::Friend(2);
        let p = PathBuf::from("synthetic.png");
        let error_id = review_error_id(&ctx);
        let other_error_id = review_error_id_for(egui::ViewportId::from_hash_of("synthetic-detached-chat"));
        assert!(!observe_attachment_surface(&ctx, AttachmentSurface::Direct(id)));
        assert!(observe_attachment_surface(&ctx, AttachmentSurface::Direct(id)));
        replace_image_draft(&ctx, 1, 4, recipient, Some(p.clone()));
        ctx.data_mut(|data| {
            data.insert_temp(id, client::ChatAttachment::Image(p.clone()));
            data.insert_temp(id.with("image-picker"), ImagePicker::default());
            data.insert_temp(id.with("selected-frame"), 0_u64);
            data.insert_temp(error_id, id);
            data.insert_temp(other_error_id, id);
        });
        assert!(!observe_attachment_surface(&ctx, AttachmentSurface::Group));
        assert!(!observe_attachment_surface(&ctx, AttachmentSurface::Direct(id)));
        assert!(ctx.data(|data| data.get_temp::<client::ChatAttachment>(id)).is_none());
        assert!(ctx.data(|data| data.get_temp::<ImagePicker>(id.with("image-picker"))).is_none());
        assert!(ctx.data(|data| data.get_temp::<u64>(id.with("selected-frame"))).is_none());
        assert!(ctx.data(|data| data.get_temp::<Id>(error_id)).is_none());
        assert_eq!(ctx.data(|data| data.get_temp::<Id>(other_error_id)), Some(id));
        assert_eq!(image_draft(&ctx, 1, 4, recipient), Some(p));
    }

    #[test]
    fn cancellation_beats_both_address_and_row_selection_without_filesystem_io() {
        let path = || PathBuf::from("synthetic.png");
        assert!(picker_intent(true, false, Some(path()), None).is_err());
        assert!(picker_intent(false, true, None, Some((true, path()))).is_err());
        assert!(picker_intent(true, true, Some(path()), Some((false, path()))).is_err());
        assert!(matches!(
            picker_intent(false, false, Some(path()), None),
            Ok(Some(PickerIntent::Address(_)))
        ));
    }

    #[test]
    fn conflicting_address_and_row_require_a_fresh_unambiguous_choice() {
        let address = PathBuf::from("typed/synthetic.png");
        let row = PathBuf::from("listed/synthetic.png");
        assert!(matches!(
            picker_intent(false, false, Some(address), Some((true, row.clone()))),
            Ok(None)
        ));
        assert!(matches!(
            picker_intent(false, false, None, Some((true, row.clone()))),
            Ok(Some(PickerIntent::Row { is_file: true, path })) if path == row
        ));
    }

    #[test]
    fn failed_directory_read_retires_rows_but_keeps_the_address_for_retry() {
        let parent = PathBuf::from("fixture/previous");
        let previous = parent.join("synthetic.png");
        let retry_address = String::from("fixture/unreadable");
        let mut picker = ImagePicker {
            directory: parent.clone(),
            address: retry_address.clone(),
            entries: vec![(true, previous)],
            error: None,
        };

        picker.reject_directory_read(String::from("synthetic read failure"));

        assert!(picker.entries.is_empty());
        assert_eq!(picker.directory, parent);
        assert_eq!(picker.address, retry_address);
        assert_eq!(picker.error.as_deref(), Some("synthetic read failure"));
    }

    #[test]
    fn listed_image_must_still_be_a_file_before_it_can_open_the_review() {
        let path = PathBuf::from("synthetic fixture/image.WEBP");
        let row = || PickerIntent::Row { is_file: true, path: path.clone() };
        let address = || PickerIntent::Address(path.clone());

        assert!(matches!(row().resolve(|_| false, |_| false), PickerTarget::StaleFile));
        assert!(matches!(row().resolve(|candidate| candidate == path.as_path(), |_| false),
            PickerTarget::Image(selected) if selected == path));
        assert!(matches!(address().resolve(|_| true, |_| false),
            PickerTarget::Image(selected) if selected == path));
        assert!(matches!(address().resolve(|_| false, |_| false), PickerTarget::StaleFile));
        assert!(matches!(address().resolve(|_| false, |_| true),
            PickerTarget::Folder(selected) if selected == path));
        assert!(matches!(PickerIntent::Row {
            is_file: false, path: path.clone(),
        }.resolve(|_| panic!("folder rows must not be promoted to images"), |_| false),
            PickerTarget::Folder(selected) if selected == path));
        assert!(matches!(PickerIntent::Row {
            is_file: true, path: PathBuf::from("synthetic.txt"),
        }.resolve(|_| true, |_| false), PickerTarget::StaleFile));
    }

    #[test]
    fn picker_row_identity_does_not_follow_a_reused_list_position() {
        let left = Path::new("left/synthetic.png");
        let right = Path::new("right/synthetic.png");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let picker = Id::new("synthetic-picker");
        let mut previous = None;
        let mut reordered = None;
        let mut other_kind = None;
        let mut other_picker = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            previous = Some([left, right].map(|path| picker_row(ui, &theme, picker, path, true).id));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            reordered = Some([right, left].map(|path| picker_row(ui, &theme, picker, path, true).id));
            other_kind = Some(picker_row(ui, &theme, picker, left, false).id);
            other_picker = Some(picker_row(ui, &theme, picker.with("other"), left, true).id);
        });
        textures.finish(&mut out);
        let previous = previous.unwrap();
        let reordered = reordered.unwrap();

        assert_eq!(previous[1], reordered[0]);
        assert_eq!(previous[0], reordered[1]);
        assert_ne!(previous[0], reordered[0]);
        assert_ne!(Some(previous[0]), other_kind);
        assert_ne!(Some(previous[0]), other_picker);
    }

    #[test]
    fn escape_closes_the_picker_and_is_consumed() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let t = Theme::default();
        let id = Id::unique("test-chat-image-picker");
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(ImagePicker::default().show(ui, &t, id), PickerResult::Pending);
        });
        textures.finish(&mut output);
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let picker = ui
                .data_mut(|data| data.remove_temp::<ImagePicker>(id))
                .unwrap();
            assert_eq!(picker.show(ui, &t, id), PickerResult::Canceled);
            assert!(!ui.input(|input| input.key_pressed(Key::Escape)));
            assert!(ui.data(|data| data.get_temp::<ImagePicker>(id)).is_none());
        });
        textures.finish(&mut output);
    }
}


#[cfg(test)]
mod m47r_dm_file_tests {
    use super::*;
    use super::super::community::{AttachmentReview, attachment_review};
    use crate::test_textures::FrameTextures;
    use client::ChatAttachment;

    fn center(output: &egui::FullOutput, needle: &str) -> Option<egui::Pos2> {
        fn find(shape: &egui::Shape, needle: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.job.text.contains(needle) =>
                    Some(text.galley.mesh_bounds.translate(text.pos.to_vec2()).center()),
                egui::Shape::Vec(items) => items.iter().find_map(|item| find(item, needle)),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|item| find(&item.shape, needle))
    }

    struct Frames {
        ctx: egui::Context,
        textures: FrameTextures,
        theme: Theme,
        width: f32,
        n: u64,
    }
    impl Frames {
        fn new(width: f32, zoom: f32) -> Self {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(zoom);
            Self { ctx, textures: FrameTextures::default(), theme: Theme::default(), width, n: 0 }
        }
        fn draw(&mut self, events: Vec<egui::Event>, mut body: impl FnMut(&mut Ui, &Theme)) -> egui::FullOutput {
            self.n += 1;
            self.ctx.run_ui(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(self.width, 620.0))),
                time: Some(self.n as f64 * 0.05), focused: true, events, ..Default::default()
            }, |ui| body(ui, &self.theme))
        }
        fn review(&mut self, id: Id, path: &Path, review: &mut LocalImageReview,
            events: Vec<egui::Event>, color: Option<egui::Color32>)
            -> (AttachmentReview, Option<egui::Pos2>, Option<egui::Pos2>, Option<egui::TextureId>)
        {
            let mut result = AttachmentReview::Keep;
            let mut output = self.draw(events, |ui, theme| {
                result = attachment_review(ui, theme, id, &ChatAttachment::Image(path.to_owned()),
                    Some(review), true, None);
            });
            let repick = center(&output, t!("Upload an image"));
            let send = review_send_center(&output);
            let texture = review.texture().map(egui::TextureHandle::id)
                .filter(|id| local_texture_painted(&output, *id));
            self.textures.with_frame(&mut output, |resident, output| {
                if let Some(id) = texture {
                    assert_local_texture(&self.ctx, resident, output, id,
                        color.expect("unavailable selection must not paint old pixels"));
                }
            });
            (result, repick, send, texture)
        }
    }

    #[test]
    fn m47r_size_ceiling_accepts_exact_size_and_rejects_one_more_before_work() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ceiling.png");
        image::RgbaImage::from_pixel(5, 4, image::Rgba([70, 40, 20, 255])).save(&path).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(MAX_REVIEW_BYTES).unwrap();
        assert_eq!(file_stamp(&file.metadata().unwrap()).unwrap().len, MAX_REVIEW_BYTES);
        let (_, pixels) = decode_local_image(&path).expect("valid PNG at exact encoded cap");
        assert_eq!(pixels.size, [5, 4]);
        file.set_len(MAX_REVIEW_BYTES + 1).unwrap();
        assert!(decode_local_image(&path).is_none());
        let ctx = egui::Context::default();
        let peer = ChatRecipient::Friend(37);
        let mut review = LocalImageReview::stage(&ctx, 1, 4, peer, path.clone());
        assert_eq!(image_draft(&ctx, 1, 4, peer), Some(path));
        review.poll(&ctx);
        assert!(review.unavailable(), "over-cap image must fail synchronously, without a decoder job");
        assert!(review.texture().is_none());
        review.rollback(&ctx);
        assert!(image_draft(&ctx, 1, 4, peer).is_none());
    }

    #[test]
    fn m47r_failed_review_pick_again_then_cancel_restores_original_draft() {
        super::super::with_language(i18n::Lang::English, run_failure_recovery);
    }

    fn run_failure_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let previous = temp.path().join("prior.png");
        let good = temp.path().join("replacement.png");
        let corrupt = temp.path().join("corrupt.png");
        let large = temp.path().join("large.png");
        let color = egui::Color32::from_rgb(10, 80, 170);
        image::RgbaImage::from_pixel(5, 4, image::Rgba([70, 40, 20, 255])).save(&previous).unwrap();
        image::RgbaImage::from_pixel(20, 16, image::Rgba([10, 80, 170, 255])).save(&good).unwrap();
        // Valid PNG + trailing bytes tests the actual encoded-size boundary independently of corruption.
        std::fs::copy(&good, &large).unwrap();
        std::fs::OpenOptions::new().write(true).open(&large).unwrap().set_len(MAX_REVIEW_BYTES + 1).unwrap();
        std::fs::write(&corrupt, b"\x89PNG\r\n\x1a\ntruncated image").unwrap();

        for (idx, (bad, width, zoom)) in [(&large, 640.0, 1.0), (&corrupt, 420.0, 1.5)].into_iter().enumerate() {
            let mut frames = Frames::new(width, zoom);
            let peer = ChatRecipient::Friend(37);
            replace_image_draft(&frames.ctx, 1, 4, peer, Some(previous.clone()));
            let mut bad_review = LocalImageReview::stage(&frames.ctx, 1, 4, peer, bad.clone());
            let review_id = Id::unique("m47r-bad-review");
            let (repick, send) = (0..150).find_map(|_| {
                let (decision, retry, send, _) = frames.review(review_id, bad, &mut bad_review, vec![], None);
                assert!(matches!(decision, AttachmentReview::Keep | AttachmentReview::Unavailable));
                if idx == 0 { assert_eq!(decision, AttachmentReview::Unavailable); }
                if let (AttachmentReview::Unavailable, Some(retry), Some(send)) = (decision, retry, send) {
                    return Some((retry, send));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                None
            }).expect("failed review must render Send and fresh image selection");
            assert_eq!(image_draft(&frames.ctx, 1, 4, peer), Some(previous.clone()));
            assert_eq!(frames.ctx.data(|d| d.get_temp::<Id>(review_error_id_for(egui::ViewportId::ROOT))), Some(review_id));
            for pressed in [true, false] {
                assert_eq!(frames.review(review_id, bad, &mut bad_review, test_click(send, pressed), None).0,
                    AttachmentReview::Unavailable, "unavailable files must not produce Submit");
            }
            assert_eq!(frames.review(review_id, bad, &mut bad_review, test_click(repick, true), None).0,
                AttachmentReview::Unavailable);
            assert_eq!(frames.review(review_id, bad, &mut bad_review, test_click(repick, false), None).0,
                AttachmentReview::PickAgain);
            assert!(frames.ctx.data(|d| d.get_temp::<Id>(review_error_id_for(egui::ViewportId::ROOT))).is_none());
            drop(bad_review);

            // Mirror the caller's PickAgain edge, but confine the real picker to synthetic files.
            let picker_id = Id::unique("m47r-fresh-picker");
            let mut picker = ImagePicker::default();
            picker.open(temp.path().to_owned());
            let mut picker = Some(picker);
            let mut draw_picker = |frames: &mut Frames, events| {
                let mut outcome = None;
                let mut output = frames.draw(events, |ui, theme| {
                    outcome = Some(picker.take().expect("pending picker").draw(ui, theme, picker_id));
                });
                let row = center(&output, "replacement.png");
                frames.textures.finish(&mut output);
                match outcome.unwrap() {
                    PickerOutcome::Pending(next) => { picker = Some(next); (row, None) }
                    PickerOutcome::Picked(path) => (row, Some(path)),
                    PickerOutcome::Canceled => panic!("inside picker click must not dismiss"),
                }
            };
            assert!(draw_picker(&mut frames, vec![]).1.is_none());
            let row = draw_picker(&mut frames, vec![]).0.expect("replacement file row painted");
            assert!(draw_picker(&mut frames, test_click(row, true)).1.is_none());
            let chosen = draw_picker(&mut frames, test_click(row, false)).1.expect("fresh picker choice");
            assert_eq!(chosen, good);

            let mut new_review = LocalImageReview::stage(&frames.ctx, 1, 4, peer, chosen.clone());
            let ready_id = Id::unique("m47r-replacement-review");
            let painted = (0..150).find_map(|_| {
                let (decision, _, _, painted) = frames.review(ready_id, &chosen, &mut new_review, vec![], Some(color));
                assert_eq!(decision, AttachmentReview::Keep);
                if painted.is_none() { std::thread::sleep(std::time::Duration::from_millis(10)); }
                painted
            });
            assert!(painted.is_some(), "new review must draw the real replacement pixels");
            assert_eq!(image_draft(&frames.ctx, 1, 4, peer), Some(previous.clone()));
            assert_eq!(frames.review(ready_id, &chosen, &mut new_review,
                vec![test_key(Key::Escape, true)], Some(color)).0, AttachmentReview::Cancel);
            drop(new_review);
            let mut output = frames.draw(vec![test_key(Key::Escape, false)], |_, _| {});
            frames.textures.finish(&mut output);
            assert!(frames.textures.image(painted.unwrap()).is_none(), "cancel must release the preview");
            assert_eq!(image_draft(&frames.ctx, 1, 4, peer), Some(previous.clone()));
        }
    }
}
