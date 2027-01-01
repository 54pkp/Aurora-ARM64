//! Owned screenshot crop-copy service for the desktop viewer and Big Picture gallery.
//! Preview and publication use the same oriented decoded RGBA pixel rectangle;
//! a review is not a permission to overwrite, delete, upload, or share.
use super::{Scope, Screenshots, ShotDecodeLease, ShotStamp, MAX_SHOT_ALLOC, MAX_SHOT_DIM,
    gallery_filter, shot_stamp};
use extensions::Ctx;
use image::{ImageEncoder, ImageFormat, RgbaImage};
use local::media_manager::MediaKind;
use model::AppId;
use sha2::{Digest, Sha256};
use std::{io::{self, Cursor, Write}, path::{Path, PathBuf}};

const MAX_INPUT: u64 = 40 << 20; // also admits our own bounded PNG output
const MAX_RGBA: u64 = 32 << 20; // a 4K RGBA raster fits, >8 Mi pixels does not
const MAX_PNG: usize = 40 << 20;
const PREVIEW_SIDE: u32 = 640;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CropError {
    Unavailable,
    Stale,
    InvalidSelection,
    TooLarge,
    Cancelled,
    ReadFailed,
    DecodeFailed,
    EncodeFailed,
    PermissionDenied,
    StorageFull,
    WriteFailed,
    NameCollision,
    // A new file may already exist; never retry, remove or claim success.
    PublicationUnconfirmed,
}

/// Half-open pixel bounds in the EXIF-oriented decoded image coordinates, not the
/// downsampled display texture, normalized coordinates or a viewport rect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

fn raster_len(width: u32, height: u32) -> Result<usize, CropError> {
    if width == 0 || height == 0 || width > MAX_SHOT_DIM || height > MAX_SHOT_DIM {
        return Err(CropError::InvalidSelection);
    }
    let bytes = u64::from(width).checked_mul(u64::from(height))
        .and_then(|value| value.checked_mul(4)).ok_or(CropError::TooLarge)?;
    if bytes > MAX_RGBA { return Err(CropError::TooLarge); }
    usize::try_from(bytes).map_err(|_| CropError::TooLarge)
}

fn crop_pixels(image: &RgbaImage, rect: CropRect) -> Result<RgbaImage, CropError> {
    raster_len(image.width(), image.height())?;
    raster_len(rect.width, rect.height)?;
    if rect.x.checked_add(rect.width).is_none_or(|right| right > image.width())
        || rect.y.checked_add(rect.height).is_none_or(|bottom| bottom > image.height())
    { return Err(CropError::InvalidSelection); }
    Ok(image::imageops::crop_imm(image, rect.x, rect.y, rect.width, rect.height).to_image())
}

fn small_preview(pixels: &RgbaImage) -> RgbaImage {
    // Bound the preview without changing the selected source pixel crop.
    if pixels.width() <= PREVIEW_SIDE && pixels.height() <= PREVIEW_SIDE {
        pixels.clone()
    } else {
        // The same raw crop is used for both this preview and PNG encoding.
        // thumbnail performs aspect-preserving downsampling only.
        let scale = (f64::from(PREVIEW_SIDE) / f64::from(pixels.width()))
            .min(f64::from(PREVIEW_SIDE) / f64::from(pixels.height()));
        let width = (f64::from(pixels.width()) * scale).round().max(1.0) as u32;
        let height = (f64::from(pixels.height()) * scale).round().max(1.0) as u32;
        image::imageops::thumbnail(pixels, width.min(PREVIEW_SIDE), height.min(PREVIEW_SIDE))
    }
}

fn oriented_dimensions(
    (width, height): (u32, u32),
    orientation: image::metadata::Orientation,
) -> (u32, u32) {
    use image::metadata::Orientation;
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        Orientation::NoTransforms
        | Orientation::Rotate180
        | Orientation::FlipHorizontal
        | Orientation::FlipVertical => (width, height),
    }
}

fn decode_pixels(bytes: &[u8]) -> Result<RgbaImage, CropError> {
    use image::ImageDecoder as _;
    if bytes.is_empty() || bytes.len() as u64 > MAX_INPUT { return Err(CropError::TooLarge); }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| CropError::DecodeFailed)?;
    if !matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg)) {
        return Err(CropError::DecodeFailed);
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SHOT_DIM);
    limits.max_image_height = Some(MAX_SHOT_DIM);
    limits.max_alloc = Some(MAX_SHOT_ALLOC);
    reader.limits(limits.clone());
    // Inspect raw and EXIF-oriented dimensions before decoding or allocating the RGBA raster.
    let mut decoder = reader.into_decoder().map_err(|_| CropError::DecodeFailed)?;
    let (raw_width, raw_height) = decoder.dimensions();
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let (width, height) = oriented_dimensions((raw_width, raw_height), orientation);
    let raw_expected = raster_len(raw_width, raw_height)?;
    let expected = raster_len(width, height)?;
    if raw_expected != expected {
        return Err(CropError::DecodeFailed);
    }
    limits
        .reserve(decoder.total_bytes())
        .map_err(|_| CropError::DecodeFailed)?;
    decoder.set_limits(limits).map_err(|_| CropError::DecodeFailed)?;
    let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(|_| CropError::DecodeFailed)?;
    decoded.apply_orientation(orientation);
    let pixels = decoded.into_rgba8();
    if pixels.dimensions() != (width, height) || pixels.as_raw().len() != expected {
        return Err(CropError::DecodeFailed);
    }
    // Matches Screenshots::decode_file's EXIF-oriented decoded coordinates.
    Ok(pixels)
}

struct BoundedPng {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl Write for BoundedPng {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.bytes.len().checked_add(buf.len()).is_none_or(|len| len > self.limit) {
            self.exceeded = true;
            return Err(io::Error::other("crop encode size limit"));
        }
        self.bytes.try_reserve_exact(buf.len()).map_err(|_| io::Error::other("crop encode allocation"))?;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

fn encode_pixels(pixels: &RgbaImage) -> Result<Vec<u8>, CropError> {
    raster_len(pixels.width(), pixels.height())?;
    let mut writer = BoundedPng { bytes: Vec::new(), limit: MAX_PNG, exceeded: false };
    let encoded = image::codecs::png::PngEncoder::new(&mut writer)
        .write_image(pixels.as_raw(), pixels.width(), pixels.height(), image::ExtendedColorType::Rgba8);
    if writer.exceeded { return Err(CropError::TooLarge); }
    encoded.map_err(|_| CropError::EncodeFailed)?;
    if writer.bytes.is_empty() { return Err(CropError::EncodeFailed); }
    Ok(writer.bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectoryWitness {
    root: (u64, u64),
    parent: (u64, u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    scope: Scope,
    lease: ShotDecodeLease,
    app_id: AppId,
    filter_app: Option<AppId>,
    filter_kind: Option<MediaKind>,
    view_epoch: u64,
    ticket: u64,
}

fn owned_path(scope: &Scope, app_id: AppId, path: &Path) -> Option<PathBuf> {
    if scope.shared || app_id == 0 || !scope.root.is_absolute() { return None; }
    let account = model::account_id(scope.owner?);
    if account == 0 { return None; }
    let expected = scope.root.join("userdata").join(account.to_string())
        .join("760").join("remote").join(app_id.to_string()).join("screenshots");
    let name = path.file_name()?;
    if path.parent()? != expected || name.as_encoded_bytes().starts_with(b".") { return None; }
    let extension = path.extension()?.to_str()?;
    if !["png", "jpg", "jpeg"].iter().any(|candidate| extension.eq_ignore_ascii_case(candidate)) {
        return None;
    }
    Some(expected)
}

/// A validated full raster, bound to one selected decoded viewer generation.
/// Non-cloneable; dropping it is local cancellation. No files are created.
pub(crate) struct CropDraft {
    binding: Binding,
    directory: DirectoryWitness,
    source_hash: [u8; 32],
    pixels: RgbaImage,
}

impl CropDraft {
    pub(crate) fn dimensions(&self) -> (u32, u32) { self.pixels.dimensions() }

    pub(crate) fn preview(&self, rect: CropRect) -> Result<RgbaImage, CropError> {
        let crop = crop_pixels(&self.pixels, rect)?;
        Ok(small_preview(&crop))
    }

    pub(super) fn is_current(&self, gallery: &Screenshots, ctx: &Ctx) -> bool {
        gallery.crop_binding_current(ctx, &self.binding)
    }
}

/// The exact selected pixels that will be encoded, not a path or UI texture.
/// The UI must actually present this preview and dimensions, then call
/// confirm_crop_copy only from a separate fresh affirmative action.
pub(crate) struct CropReview {
    binding: Binding,
    directory: DirectoryWitness,
    source_hash: [u8; 32],
    rect: CropRect,
    pixels: RgbaImage,
    reviewed_frame: u64,
}

impl CropReview {
    pub(crate) fn rect(&self) -> CropRect { self.rect }
    pub(crate) fn preview(&self) -> RgbaImage { small_preview(&self.pixels) }
    pub(crate) fn dimensions(&self) -> (u32, u32) { self.pixels.dimensions() }
    pub(super) fn reviewed_frame(&self) -> u64 { self.reviewed_frame }
    pub(super) fn is_current(&self, gallery: &Screenshots, ctx: &Ctx) -> bool {
        gallery.crop_binding_current(ctx, &self.binding)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CropCopy {
    pub path: PathBuf,
    pub dimensions: (u32, u32),
    pub bytes: u64,
    pub sha256: [u8; 32],
}

fn fresh_affirmative(confirmed: bool, reviewed_frame: u64, now: u64,
    pass: usize, discard: bool, focused: bool) -> bool {
    confirmed && now > reviewed_frame && pass == 0 && !discard && focused
}

impl Screenshots {
    /// Invalidate even an externally held draft or review. Call when the
    /// crop UI is dismissed/replaced; close_viewer calls this too.
    pub(crate) fn cancel_crop_copy(&mut self) {
        self.crop_ui = None;
        self.crop_ticket = self.crop_ticket.wrapping_add(1);
    }

    pub(super) fn can_begin_crop_copy(&self, ctx: &Ctx) -> bool {
        let Some(scope) = self.crop_live_scope(ctx).cloned() else { return false };
        let Some(lease) = self.viewer_decoded.clone() else { return false };
        let Some(view_epoch) = self.view_epoch else { return false };
        let Some(app_id) = self.shots.iter().find(|entry| entry.path == lease.source.path
            && entry.kind == MediaKind::Screenshot && entry.stamp == Some(lease.source.stamp))
            .map(|entry| entry.app_id) else { return false };
        let binding = Binding {
            scope, lease, app_id, filter_app: self.filter_app,
            filter_kind: self.filter_kind, view_epoch, ticket: self.crop_ticket,
        };
        self.crop_binding_current(ctx, &binding)
    }

    #[cfg(all(test, not(target_os = "linux")))]
    pub(super) fn test_draft_for_current_viewer(
        &mut self,
        ctx: &Ctx,
        pixels: RgbaImage,
    ) -> Result<CropDraft, CropError> {
        self.cancel_crop_copy();
        let scope = self.crop_live_scope(ctx).ok_or(CropError::Stale)?.clone();
        let lease = self.viewer_decoded.as_ref().ok_or(CropError::Stale)?.clone();
        let app_id = self.shots.iter().find(|entry| entry.path == lease.source.path
            && entry.kind == MediaKind::Screenshot && entry.stamp == Some(lease.source.stamp))
            .map(|entry| entry.app_id).ok_or(CropError::Stale)?;
        let binding = Binding {
            scope, lease, app_id, filter_app: self.filter_app,
            filter_kind: self.filter_kind, view_epoch: self.view_epoch.ok_or(CropError::Stale)?,
            ticket: self.crop_ticket,
        };
        if !self.crop_binding_current(ctx, &binding) {
            return Err(CropError::Stale);
        }
        raster_len(pixels.width(), pixels.height())?;
        Ok(CropDraft {
            binding,
            directory: DirectoryWitness { root: (1, 1), parent: (1, 2) },
            source_hash: [0; 32],
            pixels,
        })
    }

    fn crop_live_scope(&self, ctx: &Ctx) -> Option<&Scope> {
        let scope = self.owned_delete_scope()?;
        let owner = (client::store::preview_root().is_none()
            && ctx.state.phase == client::state::Phase::LoggedIn && ctx.state.account != "demo")
            .then_some(ctx.state.steam_id).filter(|id| model::account_id(*id) != 0);
        (scope.owner == owner && owner.is_some() && scope.root == ctx.local.steam_root
            && self.view_epoch == Some(ctx.state.launch_epoch)
            && self.confirm_delete.is_none()).then_some(scope)
    }

    fn crop_binding_current(&self, ctx: &Ctx, binding: &Binding) -> bool {
        self.crop_live_scope(ctx) == Some(&binding.scope)
            && self.crop_ticket == binding.ticket && self.generation == binding.lease.generation
            && self.view_epoch == Some(binding.view_epoch)
            && self.filter_app == binding.filter_app && self.filter_kind == binding.filter_kind
            && self.viewer_decoded.as_ref() == Some(&binding.lease)
            && self.viewer.as_ref() == Some(&binding.lease.source.path)
            && self.viewer_tex.as_ref().is_some_and(|(path, _)| path == &binding.lease.source.path)
            && self.viewer_pending.is_none() && self.viewer_err.is_none()
            && self.delete_source_listed(&binding.lease.source)
            && owned_path(&binding.scope, binding.app_id, &binding.lease.source.path).is_some()
            && self.shots.iter().any(|entry| entry.path == binding.lease.source.path
                && entry.app_id == binding.app_id && entry.kind == MediaKind::Screenshot
                && entry.stamp == Some(binding.lease.source.stamp)
                && gallery_filter(binding.filter_app, binding.filter_kind)
                    .accepts(Some(entry.app_id), entry.kind, false))
    }

    /// Begin only from a successfully decoded, currently selected owned image.
    /// The operation is bounded but reads/decodes; a future UI should arrange
    /// its worker without allowing a late result to override the live lease.
    pub(crate) fn begin_crop_copy(&mut self, ctx: &Ctx) -> Result<CropDraft, CropError> {
        self.cancel_crop_copy();
        let scope = self.crop_live_scope(ctx).ok_or(CropError::Stale)?.clone();
        let lease = self.viewer_decoded.as_ref().ok_or(CropError::Stale)?.clone();
        let app_id = self.shots.iter().find(|entry| entry.path == lease.source.path
            && entry.kind == MediaKind::Screenshot && entry.stamp == Some(lease.source.stamp))
            .map(|entry| entry.app_id).ok_or(CropError::Stale)?;
        let binding = Binding { scope, lease, app_id, filter_app: self.filter_app,
            filter_kind: self.filter_kind, view_epoch: self.view_epoch.ok_or(CropError::Stale)?,
            ticket: self.crop_ticket };
        if !self.crop_binding_current(ctx, &binding) { return Err(CropError::Stale); }
        #[cfg(target_os = "linux")]
        {
            let draft = native::read_draft(binding)?;
            if !self.crop_binding_current(ctx, &draft.binding) { return Err(CropError::Stale); }
            Ok(draft)
        }
        #[cfg(not(target_os = "linux"))]
        { let _ = binding; Err(CropError::Unavailable) }
    }

    /// Freeze one reviewed crop. The preview of the returned review is the
    /// only preview that a subsequent affirmative action may publish.
    pub(crate) fn review_crop_copy(&self, ctx: &Ctx, draft: CropDraft, rect: CropRect)
        -> Result<CropReview, CropError>
    {
        if !self.crop_binding_current(ctx, &draft.binding) { return Err(CropError::Stale); }
        freeze_crop(draft, rect, self.ctx.cumulative_frame_nr())
    }

    /// Consume a single review, even on error/cancel. No mutation is possible
    /// from preview, opening, resizing, navigation, or an old confirmation.
    /// Return a successful receipt only for a verified new PNG; caller must
    /// explicitly refresh/route the gallery, never infer success from a path.
    pub(crate) fn confirm_crop_copy(&mut self, ctx: &Ctx, review: CropReview, confirmed: bool)
        -> Result<CropCopy, CropError>
    {
        let focused = self.ctx.input(|input| input.raw.focused && input.viewport().focused != Some(false)
            && input.viewport().minimized != Some(true)
            && !input.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false))));
        let current = self.crop_binding_current(ctx, &review.binding);
        // Never cancel a newer review as a side effect of an old result.
        if self.crop_ticket == review.binding.ticket { self.cancel_crop_copy(); }
        if !confirmed { return Err(CropError::Cancelled); }
        if !current || !fresh_affirmative(confirmed, review.reviewed_frame, self.ctx.cumulative_frame_nr(),
            self.ctx.current_pass_index() as usize, self.ctx.will_discard(), focused) { return Err(CropError::Stale); }
        #[cfg(target_os = "linux")]
        { native::publish_copy(review, || true) }
        #[cfg(not(target_os = "linux"))]
        { let _ = review; Err(CropError::Unavailable) }
    }
}


fn freeze_crop(draft: CropDraft, rect: CropRect, reviewed_frame: u64) -> Result<CropReview, CropError> {
    let pixels = crop_pixels(&draft.pixels, rect)?;
    Ok(CropReview {
        binding: draft.binding, directory: draft.directory, source_hash: draft.source_hash,
        rect, pixels, reviewed_frame,
    })
}

/// SteamGameMode Gallery owns a different decoded view from the Screenshots
/// extension. Carry its actual displayed version and already-open album
/// directory to the worker; neither a row ordinal nor a pathname is a lease.
#[cfg(target_os = "linux")]
pub(crate) struct GalleryCropSource {
    pub(crate) owner: model::SteamId,
    pub(crate) root: PathBuf,
    pub(crate) app: AppId,
    pub(crate) path: PathBuf,
    pub(crate) directory: std::sync::Arc<std::fs::File>,
    pub(crate) version: (u64, u64, u64, i64, i64, (i64, i64)),
    pub(crate) login: u64,
    pub(crate) visit: u64,
    pub(crate) instance: u64,
}

#[cfg(target_os = "linux")]
pub(crate) struct GalleryCropPermit {
    clock: std::time::Instant,
    pulse: std::sync::atomic::AtomicU64,
    state: std::sync::atomic::AtomicU8,
}

#[cfg(target_os = "linux")]
impl GalleryCropPermit {
    const OPEN: u8 = 0;
    const ARMED: u8 = 1;
    const CLAIMED: u8 = 2;
    const RETIRED: u8 = 3;
    // Bound liveness if a gallery is replaced without another render. A
    // current publication worker requests a new owner frame while waiting.
    const PULSE_MAX_MS: u64 = 750;

    pub(crate) fn new() -> Self {
        Self {
            clock: std::time::Instant::now(),
            pulse: std::sync::atomic::AtomicU64::new(0),
            state: std::sync::atomic::AtomicU8::new(Self::OPEN),
        }
    }

    fn tick(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX - 1).saturating_add(1)
    }

    pub(crate) fn pulse_current_owner(&self) {
        self.pulse.store(self.tick(), std::sync::atomic::Ordering::Release);
    }

    fn is_recent_at(now: u64, pulse: u64) -> bool {
        pulse != 0 && now.checked_sub(pulse).is_some_and(|age| age <= Self::PULSE_MAX_MS)
    }

    fn recent(&self) -> bool {
        let pulse = self.pulse.load(std::sync::atomic::Ordering::Acquire);
        Self::is_recent_at(self.tick(), pulse)
    }

    fn may_prepare(&self) -> bool { self.recent() && self.is_open() }

    fn is_open(&self) -> bool {
        self.state.load(std::sync::atomic::Ordering::Acquire) == Self::OPEN
    }

    /// Call only on a fresh affirmative event in the reviewed owner's frame.
    pub(crate) fn arm(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.recent() && self.state.compare_exchange(Self::OPEN, Self::ARMED,
            Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    pub(crate) fn revoke(&self) {
        use std::sync::atomic::Ordering;
        let _ = self.state.fetch_update(Ordering::AcqRel, Ordering::Acquire, |s|
            matches!(s, Self::OPEN | Self::ARMED).then_some(Self::RETIRED));
    }

    fn armed(&self) -> bool {
        self.recent() && self.state.load(std::sync::atomic::Ordering::Acquire) == Self::ARMED
    }

    fn claim_link(&self) -> bool {
        use std::sync::atomic::Ordering;
        // Cancel wins until this point; after this point only the real
        // verified publication receipt can describe the outcome.
        self.recent() && self.state.compare_exchange(Self::ARMED, Self::CLAIMED,
            Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct GalleryCropDraft {
    draft: CropDraft,
    permit: std::sync::Arc<GalleryCropPermit>,
}

#[cfg(target_os = "linux")]
pub(crate) struct GalleryCropReview {
    review: CropReview,
    permit: std::sync::Arc<GalleryCropPermit>,
}

#[cfg(target_os = "linux")]
impl GalleryCropSource {
    /// Worker-only: open and verify the exact displayed source with the signed
    /// native decoder. Only the bounded preview is handed to the renderer.
    pub(crate) fn read(self, permit: std::sync::Arc<GalleryCropPermit>)
        -> Result<(GalleryCropDraft, RgbaImage), CropError>
    {
        if !permit.may_prepare() { return Err(CropError::Cancelled); }
        let draft = native::read_gallery(self)?;
        if !permit.may_prepare() { return Err(CropError::Cancelled); }
        let preview = small_preview(&draft.pixels);
        Ok((GalleryCropDraft { draft, permit }, preview))
    }
}

#[cfg(target_os = "linux")]
impl GalleryCropDraft {
    pub(crate) fn dimensions(&self) -> (u32, u32) { self.draft.dimensions() }

    /// Worker-only: freeze the exact pixels; preview and save use this one
    /// review value. Freezing and drawing do not arm the permit.
    pub(crate) fn review(self, rect: CropRect) -> Result<(GalleryCropReview, RgbaImage), CropError> {
        if !self.permit.may_prepare() { return Err(CropError::Cancelled); }
        let review = freeze_crop(self.draft, rect, 0)?;
        let preview = review.preview();
        if !self.permit.may_prepare() { return Err(CropError::Cancelled); }
        Ok((GalleryCropReview { review, permit: self.permit }, preview))
    }
}

#[cfg(target_os = "linux")]
impl GalleryCropReview {
    pub(crate) fn dimensions(&self) -> (u32, u32) { self.review.dimensions() }

    /// Worker-only, explicit return to adjustment of this very review.
    /// Reopen the same original binding, directory and content; discard the
    /// old cropped raster before decoding a fresh bounded original preview.
    /// This neither arms nor replaces the existing one-shot permit.
    pub(crate) fn adjust(self) -> Result<(GalleryCropDraft, RgbaImage, CropRect), CropError> {
        let Self { review, permit } = self;
        if !permit.may_prepare() { return Err(CropError::Cancelled); }
        let rect = review.rect;
        let draft = native::read_adjusted(review)?;
        raster_len(rect.width, rect.height)?;
        let (width, height) = draft.dimensions();
        if rect.x.checked_add(rect.width).is_none_or(|right| right > width)
            || rect.y.checked_add(rect.height).is_none_or(|bottom| bottom > height) {
            return Err(CropError::InvalidSelection);
        }
        if !permit.may_prepare() { return Err(CropError::Cancelled); }
        let preview = small_preview(&draft.pixels);
        if !permit.may_prepare() { return Err(CropError::Cancelled); }
        Ok((GalleryCropDraft { draft, permit }, preview, rect))
    }

    /// Worker-only; final source reopen, hash and a live one-shot permit are
    /// required before the anonymous staged file is made visible.
    pub(crate) fn publish(self) -> Result<CropCopy, CropError> {
        let Self { review, permit } = self;
        if !permit.armed() { return Err(CropError::Cancelled); }
        native::publish_copy(review, || permit.claim_link())
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn w52_gallery_crop_permit_revocation_and_freshness() {
    assert!(!GalleryCropPermit::is_recent_at(1, 0));
    assert!(!GalleryCropPermit::is_recent_at(19, 20));
    assert!(GalleryCropPermit::is_recent_at(751, 1));
    assert!(!GalleryCropPermit::is_recent_at(752, 1));
    let permit = GalleryCropPermit::new();
    assert!(!permit.claim_link());
    permit.pulse_current_owner();
    assert!(permit.arm());
    assert!(!permit.arm());
    permit.revoke();
    permit.pulse_current_owner();
    assert!(!permit.claim_link());
    assert!(!permit.arm());
    let permit = GalleryCropPermit::new();
    permit.pulse_current_owner();
    assert!(permit.arm());
    assert!(permit.claim_link());
    permit.revoke();
    assert!(!permit.claim_link());
}

#[cfg(target_os = "linux")]
mod native {
    use super::*;
    use std::{
        ffi::{CString, OsStr},
        fs::File,
        io::Read,
        os::{fd::{AsRawFd, FromRawFd}, unix::fs::MetadataExt},
        path::Component,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };
    static COPY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn os_error(error: io::Error, fallback: CropError) -> CropError {
        match error.raw_os_error() {
            Some(libc::ENOSPC | libc::EDQUOT) => CropError::StorageFull,
            Some(libc::EPERM | libc::EACCES | libc::EROFS) => CropError::PermissionDenied,
            _ => fallback,
        }
    }

    // Every path component is a single normal name. Anchor at / and never
    // resolve any source/root symlink, including a replaced directory.
    fn open_at(dir: &File, name: &OsStr, flags: i32) -> io::Result<File> {
        let name = CString::new(name.as_encoded_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: name is NUL-terminated and dir is live. No create flags.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: openat returned a new owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn walk(mut dir: File, path: &Path) -> io::Result<File> {
        for component in path.components() {
            let Component::Normal(name) = component else { return Err(io::ErrorKind::InvalidInput.into()); };
            dir = open_at(&dir, name, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
        }
        Ok(dir)
    }

    fn directory_id(dir: &File) -> io::Result<(u64, u64)> {
        let meta = dir.metadata()?;
        if !meta.is_dir() || meta.ino() == 0 { return Err(io::ErrorKind::InvalidData.into()); }
        Ok((meta.dev(), meta.ino()))
    }

    struct OpenSource { parent: File, file: File, directory: DirectoryWitness }

    fn open_source(binding: &Binding) -> Result<OpenSource, CropError> {
        let scope = &binding.scope;
        let source = &binding.lease.source;
        let parent = owned_path(scope, binding.app_id, &source.path).ok_or(CropError::Stale)?;
        let root_path = scope.root.strip_prefix("/").map_err(|_| CropError::Stale)?;
        let root = walk(File::open("/").map_err(|e| os_error(e, CropError::ReadFailed))?, root_path)
            .map_err(|e| os_error(e, CropError::Stale))?;
        let root_id = directory_id(&root).map_err(|_| CropError::Stale)?;
        let relative = parent.strip_prefix(&scope.root).map_err(|_| CropError::Stale)?;
        let parent = walk(root, relative).map_err(|e| os_error(e, CropError::Stale))?;
        // The selected Steam account path alone is not an OS ownership
        // grant. Do not decode another local user's file or publish in
        // another local user's directory through a permissive mount.
        // SAFETY: geteuid has no arguments or memory effects.
        let uid = unsafe { libc::geteuid() };
        if parent.metadata().map_err(|_| CropError::Stale)?.uid() != uid {
            return Err(CropError::PermissionDenied);
        }
        let directory = DirectoryWitness { root: root_id, parent: directory_id(&parent).map_err(|_| CropError::Stale)? };
        let file = open_at(&parent, source.path.file_name().ok_or(CropError::Stale)?,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .map_err(|e| os_error(e, CropError::Stale))?;
        if file.metadata().map_err(|_| CropError::Stale)?.uid() != uid {
            return Err(CropError::PermissionDenied);
        }
        if source.stamp.inode.1 == 0 || stamp(&file) != Some(source.stamp) { return Err(CropError::Stale); }
        Ok(OpenSource { parent, file, directory })
    }

    fn stamp(file: &File) -> Option<ShotStamp> {
        shot_stamp(&file.metadata().ok()?)
    }

    fn exact_bytes(file: &File, expected: ShotStamp) -> Result<Vec<u8>, CropError> {
        if expected.len == 0 || expected.len > MAX_INPUT { return Err(CropError::TooLarge); }
        if stamp(file) != Some(expected) { return Err(CropError::Stale); }
        let cap = usize::try_from(expected.len).map_err(|_| CropError::TooLarge)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(cap.checked_add(1).ok_or(CropError::TooLarge)?)
            .map_err(|_| CropError::TooLarge)?;
        file.take(expected.len + 1).read_to_end(&mut bytes)
            .map_err(|e| os_error(e, CropError::ReadFailed))?;
        if bytes.len() != cap || stamp(file) != Some(expected) { return Err(CropError::Stale); }
        Ok(bytes)
    }

    pub(super) fn read_gallery(source: GalleryCropSource) -> Result<CropDraft, CropError> {
        if source.login == 0 || source.visit == 0 || source.instance == 0 {
            return Err(CropError::Stale);
        }
        let scope = Scope { owner: Some(source.owner), root: source.root, shared: false };
        owned_path(&scope, source.app, &source.path).ok_or(CropError::Stale)?;
        let album_dir = directory_id(&source.directory).map_err(|_| CropError::Stale)?;
        let file = open_at(&source.directory, source.path.file_name().ok_or(CropError::Stale)?,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .map_err(|e| os_error(e, CropError::Stale))?;
        let observed = file.metadata().map_err(|_| CropError::Stale)?;
        let version = (observed.dev(), observed.ino(), observed.len(),
            observed.mtime(), observed.mtime_nsec(), (observed.ctime(), observed.ctime_nsec()));
        if version != source.version { return Err(CropError::Stale); }
        let stamp = shot_stamp(&observed).ok_or(CropError::Stale)?;
        let binding = Binding {
            scope, lease: ShotDecodeLease {
                source: super::super::ShotSource { path: source.path, stamp },
                generation: source.visit, request: source.instance,
            },
            app_id: source.app, filter_app: Some(source.app), filter_kind: Some(MediaKind::Screenshot),
            view_epoch: source.login, ticket: source.instance,
        };
        read_draft_bound(binding, Some(album_dir), None)
    }

    pub(super) fn read_draft(binding: Binding) -> Result<CropDraft, CropError> {
        read_draft_bound(binding, None, None)
    }

    pub(super) fn read_adjusted(review: CropReview) -> Result<CropDraft, CropError> {
        let CropReview { binding, directory, source_hash, pixels, .. } = review;
        drop(pixels);
        read_draft_bound(binding, Some(directory.parent), Some((directory, source_hash)))
    }

    fn read_draft_bound(binding: Binding, parent: Option<(u64, u64)>,
        exact: Option<(DirectoryWitness, [u8; 32])>) -> Result<CropDraft, CropError> {
        let source = open_source(&binding)?;
        if parent.is_some_and(|expected| expected != source.directory.parent)
            || exact.is_some_and(|(expected, _)| expected != source.directory) {
            return Err(CropError::Stale);
        }
        let bytes = exact_bytes(&source.file, binding.lease.source.stamp)?;
        let source_hash = Sha256::digest(&bytes).into();
        if exact.is_some_and(|(_, expected)| expected != source_hash) {
            return Err(CropError::Stale);
        }
        let pixels = decode_pixels(&bytes)?;
        // Reopen, rather than trusting stale bytes or directory name.
        let live = open_source(&binding)?;
        if live.directory != source.directory || stamp(&source.file) != Some(binding.lease.source.stamp) {
            return Err(CropError::Stale);
        }
        Ok(CropDraft { binding, directory: source.directory, source_hash, pixels })
    }

    fn verify_source(review: &CropReview) -> Result<OpenSource, CropError> {
        let opened = open_source(&review.binding)?;
        if opened.directory != review.directory { return Err(CropError::Stale); }
        let bytes = exact_bytes(&opened.file, review.binding.lease.source.stamp)?;
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        if hash != review.source_hash { return Err(CropError::Stale); }
        Ok(opened)
    }

    // Linux anonymous staging under the exact owner screenshot directory:
    // failure drops only our own anonymous fd. No visible partial output,
    // path deletion, source modification or temporary basename to hijack.
    fn anonymous_stage(parent: &File) -> Result<File, CropError> {
        // SAFETY: valid directory fd and NUL terminated ".", mode 0600. No
        // O_EXCL: an O_TMPFILE must be linkable exactly once at publication.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), c".".as_ptr(),
            libc::O_TMPFILE | libc::O_RDWR | libc::O_CLOEXEC, 0o600 as libc::mode_t) };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if matches!(error.raw_os_error(), Some(libc::EOPNOTSUPP | libc::EINVAL | libc::EISDIR | libc::ENOSYS)) {
                return Err(CropError::Unavailable); // this filesystem cannot stage privately
            }
            return Err(os_error(error, CropError::WriteFailed));
        }
        // SAFETY: openat returned our new anonymous fd.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn link_unique(stage: &File, parent: &File) -> Result<String, CropError> {
        let proc_fd = CString::new(format!("/proc/self/fd/{}", stage.as_raw_fd())).map_err(|_| CropError::WriteFailed)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        for _ in 0..16 {
            let seq = COPY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let name = format!("aurora-crop-{now}-{seq}.png");
            let destination = CString::new(name.as_bytes()).map_err(|_| CropError::WriteFailed)?;
            // SAFETY: proc_fd names our still-open anonymous fd; the
            // destination is one normal basename in the pinned parent fd.
            // linkat does not replace an existing file/link.
            let rc = unsafe { libc::linkat(libc::AT_FDCWD, proc_fd.as_ptr(), parent.as_raw_fd(),
                destination.as_ptr(), libc::AT_SYMLINK_FOLLOW) };
            if rc == 0 { return Ok(name); }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EEXIST) {
                return Err(os_error(error, CropError::WriteFailed));
            }
        }
        Err(CropError::NameCollision)
    }

    fn verify_published(stage: &File, parent: &File, name: &str, length: u64, hash: [u8; 32])
        -> Result<(), CropError>
    {
        let result = || -> Option<()> {
            let output = open_at(parent, OsStr::new(name), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK).ok()?;
            let first = output.metadata().ok()?;
            let original = stage.metadata().ok()?;
            if !first.is_file() || first.dev() != original.dev() || first.ino() != original.ino()
                || first.len() != length { return None; }
            let before = stamp(&output)?;
            let mut digest = Sha256::new();
            let mut reader = output.take(length.checked_add(1)?);
            let mut chunk = [0u8; 64 * 1024];
            let mut read = 0u64;
            loop {
                let count = reader.read(&mut chunk).ok()?;
                if count == 0 { break; }
                read = read.checked_add(count as u64)?;
                if read > length { return None; }
                digest.update(&chunk[..count]);
            }
            let observed: [u8; 32] = digest.finalize().into();
            if read != length || observed != hash || stamp(&reader.into_inner()) != Some(before) { return None; }
            Some(())
        };
        result().ok_or(CropError::PublicationUnconfirmed)
    }

    #[cfg(test)]
    #[test]
    fn w52_crop_copy_native_failure_projection_never_implies_success() {
        for errno in [libc::ENOSPC, libc::EDQUOT] {
            assert_eq!(os_error(io::Error::from_raw_os_error(errno), CropError::WriteFailed), CropError::StorageFull);
        }
        for errno in [libc::EACCES, libc::EPERM, libc::EROFS] {
            assert_eq!(os_error(io::Error::from_raw_os_error(errno), CropError::WriteFailed), CropError::PermissionDenied);
        }
        for errno in [libc::ENOENT, libc::ENOTDIR, libc::ELOOP] {
            assert_eq!(os_error(io::Error::from_raw_os_error(errno), CropError::Stale), CropError::Stale);
        }
        assert_eq!(os_error(io::Error::from_raw_os_error(libc::EIO), CropError::WriteFailed), CropError::WriteFailed);
    }

    #[cfg(test)]
    fn synthetic_gallery_review() -> (tempfile::TempDir, PathBuf, Vec<u8>, GalleryCropReview,
        std::sync::Arc<GalleryCropPermit>, CropRect) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let owner = 76561197960265729;
        let parent = root.join("userdata").join(model::account_id(owner).to_string())
            .join("760").join("remote").join("42").join("screenshots");
        std::fs::create_dir_all(&parent).unwrap();
        let path = parent.join("synthetic.png");
        let original = RgbaImage::from_fn(8, 6, |x, y| image::Rgba([x as u8, y as u8, 37, 255]));
        let bytes = encode_pixels(&original).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let meta=std::fs::metadata(&path).unwrap();
        let source=GalleryCropSource {
            owner, root, app:42, path:path.clone(),
            directory:std::sync::Arc::new(File::open(&parent).unwrap()),
            version:(meta.dev(),meta.ino(),meta.len(),meta.mtime(),meta.mtime_nsec(),(meta.ctime(),meta.ctime_nsec())),
            login:1,visit:2,instance:3,
        };
        let permit=std::sync::Arc::new(GalleryCropPermit::new());
        permit.pulse_current_owner();
        let (draft, preview)=source.read(permit.clone()).unwrap();
        assert_eq!(preview, original);
        permit.pulse_current_owner();
        let rect=CropRect{x:1,y:2,width:4,height:3};
        let (review, preview)=draft.review(rect).unwrap();
        assert_eq!(preview,crop_pixels(&original,rect).unwrap());
        (temp,path,bytes,review,permit,rect)
    }

    #[cfg(test)]
    #[test]
    fn w52_gallery_crop_adjust_retains_exact_original_rect_and_rechecks_revocation_and_replacement() {
        let (_temp,path,bytes,review,permit,rect)=synthetic_gallery_review();
        permit.pulse_current_owner();
        let (draft,preview,retained)=review.adjust().unwrap();
        assert_eq!(retained,rect);
        assert_eq!(preview,decode_pixels(&bytes).unwrap());
        assert_eq!(draft.dimensions(),(8,6));
        assert!(permit.is_open());
        let revised=CropRect{x:0,y:0,width:2,height:2};
        permit.pulse_current_owner();
        let (review,preview)=draft.review(revised).unwrap();
        assert_eq!(preview,crop_pixels(&decode_pixels(&bytes).unwrap(),revised).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(),1);
        permit.revoke();
        assert!(matches!(review.adjust(),Err(CropError::Cancelled)));

        let (_temp,path,bytes,review,permit,_)=synthetic_gallery_review();
        let replacement=path.with_file_name("synthetic-replacement.png");
        std::fs::write(&replacement,&bytes).unwrap();
        std::fs::rename(&replacement,&path).unwrap();
        permit.pulse_current_owner();
        assert!(matches!(review.adjust(),Err(CropError::Stale)));
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(),1);
    }

    #[cfg(test)]
    #[test]
    fn w52_gallery_crop_cancel_before_claim_vs_after_claim_and_verified_publication() {
        let (_temp,path,bytes,review,permit,_)=synthetic_gallery_review();
        permit.pulse_current_owner();
        assert!(permit.arm());
        // In-flight staging may finish, but the original irreversible claim
        // loses to explicit cancellation before link. No copy becomes visible.
        let GalleryCropReview {review,permit}=review;
        assert!(matches!(publish_copy(review,|| {
            permit.revoke();
            permit.claim_link()
        }),Err(CropError::Cancelled)));
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(),1);
        assert!(!permit.arm());

        let (_temp,path,bytes,review,permit,rect)=synthetic_gallery_review();
        permit.pulse_current_owner();
        assert!(permit.arm());
        let GalleryCropReview {review,permit}=review;
        // The existing claim, once won, is the authorized publication
        // boundary; revoke racing AFTER that claim cannot fake a rollback.
        let receipt=publish_copy(review,|| {
            // Model the still-current synthetic owner at the exact claim,
            // not elapsed host scheduling during the preceding tiny fsync.
            permit.pulse_current_owner();
            assert!(permit.claim_link());
            permit.revoke();
            true
        }).unwrap();
        permit.revoke(); // also after actual link and verified publication
        assert_eq!(receipt.dimensions,(rect.width,rect.height));
        assert_ne!(receipt.path,path);
        assert_eq!(receipt.path.parent(),path.parent());
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        let saved=std::fs::read(&receipt.path).unwrap();
        assert_eq!(decode_pixels(&saved).unwrap(),crop_pixels(&decode_pixels(&bytes).unwrap(),rect).unwrap());
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(),2);
        assert!(!permit.claim_link());
        assert!(!permit.arm());
    }

    pub(super) fn publish_copy(review: CropReview, allow_link: impl FnOnce() -> bool) -> Result<CropCopy, CropError> {
        // Verify the original permissions/identity before creating anything;
        // actual encoded data is always the exact immutable reviewed pixels.
        let first = verify_source(&review)?;
        let bytes = encode_pixels(&review.pixels)?;
        let dimensions = review.pixels.dimensions();
        let length = bytes.len() as u64;
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let mut stage = anonymous_stage(&first.parent)?;
        stage.write_all(&bytes).map_err(|e| os_error(e, CropError::WriteFailed))?;
        stage.sync_all().map_err(|e| os_error(e, CropError::WriteFailed))?;
        drop(bytes);
        if stage.metadata().map_err(|_| CropError::WriteFailed)?.len() != length {
            return Err(CropError::WriteFailed);
        }
        // Final reopen rechecks the exact directory, original stamp and
        // contents; link to that directory handle (not a re-resolved path).
        let live = verify_source(&review)?;
        if !allow_link() { return Err(CropError::Cancelled); }
        let name = link_unique(&stage, &live.parent)?;
        // After link the file may exist even if the next check fails. Never
        // clean up by deleting or retrying: truthful unconfirmed outcome.
        live.parent.sync_all().map_err(|_| CropError::PublicationUnconfirmed)?;
        let after = open_source(&review.binding).map_err(|_| CropError::PublicationUnconfirmed)?;
        if after.directory != review.directory { return Err(CropError::PublicationUnconfirmed); }
        verify_published(&stage, &after.parent, &name, length, hash)?;
        let parent = owned_path(&review.binding.scope, review.binding.app_id, &review.binding.lease.source.path)
            .ok_or(CropError::PublicationUnconfirmed)?;
        Ok(CropCopy { path: parent.join(name), dimensions, bytes: length, sha256: hash })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| image::Rgba([x as u8, y as u8, (x + y) as u8, (x * 7 + y) as u8]))
    }

    #[test]
    fn w52_crop_copy_exact_pixels_preview_and_lossless_encoding() {
        let original = fixture(9, 7);
        let before = original.clone();
        let rect = CropRect { x: 2, y: 1, width: 5, height: 4 };
        let cropped = crop_pixels(&original, rect).unwrap();
        assert_eq!(small_preview(&cropped), cropped);
        let bytes = encode_pixels(&cropped).unwrap();
        let decoded = decode_pixels(&bytes).unwrap();
        assert_eq!(decoded, cropped);
        for y in 0..4 { for x in 0..5 {
            assert_eq!(decoded.get_pixel(x, y), original.get_pixel(x + 2, y + 1));
        }}
        assert_eq!(original, before);
        let single = crop_pixels(&original, CropRect { x: 8, y: 6, width: 1, height: 1 }).unwrap();
        assert_eq!(single.get_pixel(0, 0), original.get_pixel(8, 6));
        let large = fixture(1280, 720);
        let full = crop_pixels(&large, CropRect { x: 0, y: 0, width: 1280, height: 720 }).unwrap();
        assert_eq!(small_preview(&full).dimensions(), (640, 360));
        assert_eq!(decode_pixels(&encode_pixels(&full).unwrap()).unwrap(), full);
    }

    #[test]
    fn w52_crop_copy_rejects_invalid_geometry_and_bounded_output() {
        let original = fixture(9, 7);
        for rect in [
            CropRect { x: 0, y: 0, width: 0, height: 1 },
            CropRect { x: 0, y: 0, width: 1, height: 0 },
            CropRect { x: 9, y: 0, width: 1, height: 1 },
            CropRect { x: 8, y: 6, width: 2, height: 1 },
            CropRect { x: u32::MAX, y: 1, width: 1, height: 1 },
            CropRect { x: 0, y: u32::MAX, width: 1, height: 1 },
        ] {
            assert_eq!(crop_pixels(&original, rect), Err(CropError::InvalidSelection));
        }
        assert!(raster_len(3840, 2160).is_ok());
        assert_eq!(raster_len(8192, 8192), Err(CropError::TooLarge));
        assert!(raster_len(MAX_SHOT_DIM + 1, 1).is_err());
        assert!(decode_pixels(b"not image").is_err());
        // Exercise the exact writer's bound with a tiny fixture limit;
        // don't allocate a large test raster or output just to hit it.
        let mut writer = BoundedPng { bytes: Vec::new(), limit: 16, exceeded: false };
        let small = [0u8; 16];
        assert_eq!(writer.write(&small).unwrap(), 16);
        assert!(!writer.exceeded);
        assert!(writer.write(&[1]).is_err());
        assert!(writer.exceeded);
        assert_eq!(writer.bytes.as_slice(), &small);
        assert!(MAX_INPUT >= MAX_PNG as u64 && MAX_PNG > MAX_RGBA as usize);
    }

    #[test]
    fn w52_crop_copy_affirmation_and_exact_owner_path_contract() {
        assert!(fresh_affirmative(true, 7, 8, 0, false, true));
        assert!(!fresh_affirmative(false, 7, 8, 0, false, true));
        assert!(!fresh_affirmative(true, 7, 7, 0, false, true));
        assert!(!fresh_affirmative(true, 7, 8, 1, false, true));
        assert!(!fresh_affirmative(true, 7, 8, 0, true, true));
        assert!(!fresh_affirmative(true, 7, 8, 0, false, false));
        // Lexical fixture only; do not open or create any directory/files.
        let root = std::env::temp_dir().join("synthetic-crop-root");
        let owner = 76561197960265729;
        let account = model::account_id(owner);
        let scope = Scope::new(Some(owner), &root, false);
        let parent = root.join("userdata").join(account.to_string()).join("760").join("remote").join("42").join("screenshots");
        assert_eq!(owned_path(&scope, 42, &parent.join("fixture.png")), Some(parent.clone()));
        assert!(owned_path(&scope, 42, &parent.join("fixture.mp4")).is_none());
        assert!(owned_path(&scope, 42, &parent.join(".hidden.png")).is_none());
        assert!(owned_path(&scope, 43, &parent.join("fixture.png")).is_none());
        assert!(owned_path(&scope, 42, &parent.join("thumbnails").join("fixture.png")).is_none());
        assert!(owned_path(&Scope::new(Some(owner), &root, true), 42, &parent.join("fixture.png")).is_none());
        assert!(owned_path(&Scope::new(None, &root, false), 42, &parent.join("fixture.png")).is_none());
        assert!(owned_path(&scope, 42, &root.join("elsewhere.png")).is_none());
    }

    fn exif_orientation_chunk(code: u16) -> Vec<u8> {
        // Minimal Little-Endian TIFF IFD0 containing one Orientation (0x0112) SHORT entry.
        let mut chunk = Vec::with_capacity(26);
        chunk.extend_from_slice(&[0x49, 0x49, 0x2A, 0x00]); // II*\0
        chunk.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
        chunk.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
        chunk.extend_from_slice(&0x0112u16.to_le_bytes()); // Tag: Orientation
        chunk.extend_from_slice(&3u16.to_le_bytes()); // Type: SHORT
        chunk.extend_from_slice(&1u32.to_le_bytes()); // Count: 1
        chunk.extend_from_slice(&code.to_le_bytes()); // Value
        chunk.extend_from_slice(&0u16.to_le_bytes()); // Padding
        chunk.extend_from_slice(&0u32.to_le_bytes()); // Next IFD offset
        chunk
    }

    fn encode_png_with_exif(pixels: &RgbaImage, exif: Option<Vec<u8>>) -> Vec<u8> {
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

    fn encode_jpeg_with_exif(pixels: &image::RgbImage, exif: Option<Vec<u8>>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100);
        if let Some(chunk) = exif {
            encoder.set_exif_metadata(chunk).unwrap();
        }
        encoder
            .write_image(
                pixels.as_raw(),
                pixels.width(),
                pixels.height(),
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        bytes
    }

    fn asymmetric_opaque_rgba() -> RgbaImage {
        let mut img = RgbaImage::from_fn(6, 4, |x, y| {
            image::Rgba([
                (x * 37 + 11) as u8,
                (y * 53 + 17) as u8,
                (x * 19 + y * 29 + 7) as u8,
                255,
            ])
        });
        img.put_pixel(0, 0, image::Rgba([240, 20, 30, 255])); // TL: Red
        img.put_pixel(5, 0, image::Rgba([20, 230, 40, 255])); // TR: Green
        img.put_pixel(0, 3, image::Rgba([30, 40, 245, 255])); // BL: Blue
        img.put_pixel(5, 3, image::Rgba([235, 210, 25, 255])); // BR: Yellow
        img
    }

    fn assert_color_image_matches_rgba(color: &egui::ColorImage, rgba: &RgbaImage) {
        assert_eq!(color.size, [rgba.width() as usize, rgba.height() as usize]);
        let (w, h) = rgba.dimensions();
        for y in 0..h {
            for x in 0..w {
                let p = rgba.get_pixel(x, y);
                let expected = egui::Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]);
                let actual = color.pixels[y as usize * w as usize + x as usize];
                assert_eq!(actual, expected, "pixel mismatch at ({x}, {y})");
            }
        }
    }

    #[test]
    fn w53_m29yu_exif_orientation_png_decode_file_and_decode_pixels_agree_and_crop_roundtrips() {
        use image::ImageDecoder as _;
        use image::metadata::Orientation;

        let raw = asymmetric_opaque_rgba();
        let tl = *raw.get_pixel(0, 0);
        let tr = *raw.get_pixel(5, 0);
        let bl = *raw.get_pixel(0, 3);
        let br = *raw.get_pixel(5, 3);
        let dir = tempfile::tempdir().unwrap();

        for code in 1u8..=8 {
            let orient = Orientation::from_exif(code).unwrap();
            let png_bytes = encode_png_with_exif(&raw, Some(exif_orientation_chunk(u16::from(code))));
            let file_path = dir.path().join(format!("orient-{code}.png"));
            std::fs::write(&file_path, &png_bytes).unwrap();

            let decoded = decode_pixels(&png_bytes).unwrap();
            let expected_dims = if code >= 5 { (4, 6) } else { (6, 4) };
            assert_eq!(decoded.dimensions(), expected_dims, "orientation {code} dims");

            let mut expected = image::DynamicImage::ImageRgba8(raw.clone());
            expected.apply_orientation(orient);
            let expected = expected.into_rgba8();
            assert_eq!(decoded, expected, "orientation {code} pixels");

            // Explicit analytical corner checks for 3, 6, 8 and mirrored 2.
            match code {
                3 => {
                    assert_eq!(*decoded.get_pixel(0, 0), br);
                    assert_eq!(*decoded.get_pixel(5, 0), bl);
                    assert_eq!(*decoded.get_pixel(0, 3), tr);
                    assert_eq!(*decoded.get_pixel(5, 3), tl);
                }
                6 => {
                    assert_eq!(*decoded.get_pixel(0, 0), bl);
                    assert_eq!(*decoded.get_pixel(3, 0), tl);
                    assert_eq!(*decoded.get_pixel(0, 5), br);
                    assert_eq!(*decoded.get_pixel(3, 5), tr);
                }
                8 => {
                    assert_eq!(*decoded.get_pixel(0, 0), tr);
                    assert_eq!(*decoded.get_pixel(3, 0), br);
                    assert_eq!(*decoded.get_pixel(0, 5), tl);
                    assert_eq!(*decoded.get_pixel(3, 5), bl);
                }
                2 => {
                    assert_eq!(*decoded.get_pixel(0, 0), tr);
                    assert_eq!(*decoded.get_pixel(5, 0), tl);
                    assert_eq!(*decoded.get_pixel(0, 3), br);
                    assert_eq!(*decoded.get_pixel(5, 3), bl);
                }
                _ => {}
            }

            let file_full = std::fs::File::open(&file_path).unwrap();
            let ui_full = Screenshots::decode_file(file_full, None).unwrap();
            assert_color_image_matches_rgba(&ui_full, &decoded);

            // Post-orientation thumbnail cap respects both dimensions after 90/270 swap.
            let file_thumb = std::fs::File::open(&file_path).unwrap();
            let ui_thumb = Screenshots::decode_file(file_thumb, Some((4, 3))).unwrap();
            assert!(ui_thumb.size[0] <= 4 && ui_thumb.size[1] <= 3);

            // Crop -> encode (EXIF-free PNG) -> decode exact corner-pixel round-trip.
            let rect = if code >= 5 {
                CropRect { x: 1, y: 1, width: 3, height: 5 }
            } else {
                CropRect { x: 1, y: 1, width: 5, height: 3 }
            };
            let cropped = crop_pixels(&decoded, rect).unwrap();
            let exported = encode_pixels(&cropped).unwrap();
            let mut out_decoder = image::ImageReader::new(Cursor::new(exported.as_slice()))
                .with_guessed_format()
                .unwrap()
                .into_decoder()
                .unwrap();
            assert_eq!(out_decoder.orientation().unwrap(), Orientation::NoTransforms);
            let roundtripped = decode_pixels(&exported).unwrap();
            assert_eq!(roundtripped, cropped);
            for (cx, cy) in [
                (0, 0),
                (rect.width - 1, 0),
                (0, rect.height - 1),
                (rect.width - 1, rect.height - 1),
            ] {
                assert_eq!(
                    roundtripped.get_pixel(cx, cy),
                    expected.get_pixel(rect.x + cx, rect.y + cy),
                    "orientation {code} crop corner ({cx}, {cy})"
                );
            }
        }
    }

    #[test]
    fn w53_m29yu_exif_orientation_jpeg_and_fallback_without_or_with_malformed_exif() {
        let dir = tempfile::tempdir().unwrap();
        let raw_jpeg = image::RgbImage::from_fn(32, 16, |x, y| match (x >= 16, y >= 8) {
            (false, false) => image::Rgb([240, 16, 16]), // TL: Red
            (true, false) => image::Rgb([16, 235, 16]),  // TR: Green
            (false, true) => image::Rgb([16, 16, 240]),  // BL: Blue
            (true, true) => image::Rgb([240, 235, 16]),  // BR: Yellow
        });
        let is_red = |p: &image::Rgba<u8>| p[0] > 180 && p[1] < 80 && p[2] < 80;
        let is_green = |p: &image::Rgba<u8>| p[0] < 80 && p[1] > 180 && p[2] < 80;
        let is_blue = |p: &image::Rgba<u8>| p[0] < 80 && p[1] < 80 && p[2] > 180;
        let is_yellow = |p: &image::Rgba<u8>| p[0] > 180 && p[1] > 180 && p[2] < 80;

        for code in [3u8, 6, 8, 2] {
            let jpeg_bytes = encode_jpeg_with_exif(&raw_jpeg, Some(exif_orientation_chunk(u16::from(code))));
            let file_path = dir.path().join(format!("orient-{code}.jpg"));
            std::fs::write(&file_path, &jpeg_bytes).unwrap();

            let decoded = decode_pixels(&jpeg_bytes).unwrap();
            let expected_dims = if matches!(code, 6 | 8) { (16, 32) } else { (32, 16) };
            assert_eq!(decoded.dimensions(), expected_dims, "jpeg orientation {code} dims");

            let file = std::fs::File::open(&file_path).unwrap();
            let ui_img = Screenshots::decode_file(file, None).unwrap();
            assert_color_image_matches_rgba(&ui_img, &decoded);

            match code {
                3 => {
                    assert!(is_yellow(decoded.get_pixel(4, 2)));
                    assert!(is_blue(decoded.get_pixel(27, 2)));
                    assert!(is_green(decoded.get_pixel(4, 13)));
                    assert!(is_red(decoded.get_pixel(27, 13)));
                }
                6 => {
                    assert!(is_blue(decoded.get_pixel(2, 4)));
                    assert!(is_red(decoded.get_pixel(13, 4)));
                    assert!(is_yellow(decoded.get_pixel(2, 27)));
                    assert!(is_green(decoded.get_pixel(13, 27)));
                }
                8 => {
                    assert!(is_green(decoded.get_pixel(2, 4)));
                    assert!(is_yellow(decoded.get_pixel(13, 4)));
                    assert!(is_red(decoded.get_pixel(2, 27)));
                    assert!(is_blue(decoded.get_pixel(13, 27)));
                }
                2 => {
                    assert!(is_green(decoded.get_pixel(4, 2)));
                    assert!(is_red(decoded.get_pixel(27, 2)));
                    assert!(is_yellow(decoded.get_pixel(4, 13)));
                    assert!(is_blue(decoded.get_pixel(27, 13)));
                }
                _ => unreachable!(),
            }

            let rect = CropRect { x: 2, y: 2, width: expected_dims.0 - 4, height: expected_dims.1 - 4 };
            let cropped = crop_pixels(&decoded, rect).unwrap();
            let exported = encode_pixels(&cropped).unwrap();
            assert_eq!(decode_pixels(&exported).unwrap(), cropped);
        }

        // No-EXIF PNG/JPEG and malformed/out-of-range EXIF chunks fall back to NoTransforms.
        let raw_png = asymmetric_opaque_rgba();
        for (label, bytes) in [
            ("no-exif-png", encode_png_with_exif(&raw_png, None)),
            ("malformed-exif-png", encode_png_with_exif(&raw_png, Some(b"not-a-tiff-header".to_vec()))),
            ("invalid-code-exif-png", encode_png_with_exif(&raw_png, Some(exif_orientation_chunk(99)))),
        ] {
            let path = dir.path().join(format!("{label}.png"));
            std::fs::write(&path, &bytes).unwrap();
            let decoded = decode_pixels(&bytes).unwrap();
            assert_eq!(decoded, raw_png, "{label}");
            let ui_img = Screenshots::decode_file(std::fs::File::open(&path).unwrap(), None).unwrap();
            assert_color_image_matches_rgba(&ui_img, &raw_png);
        }

        let no_exif_jpeg = encode_jpeg_with_exif(&raw_jpeg, None);
        let path = dir.path().join("no-exif.jpg");
        std::fs::write(&path, &no_exif_jpeg).unwrap();
        let decoded = decode_pixels(&no_exif_jpeg).unwrap();
        assert_eq!(decoded.dimensions(), (32, 16));
        assert!(is_red(decoded.get_pixel(4, 2)));
        assert!(is_green(decoded.get_pixel(27, 2)));
        assert!(is_blue(decoded.get_pixel(4, 13)));
        assert!(is_yellow(decoded.get_pixel(27, 13)));
        let ui_img = Screenshots::decode_file(std::fs::File::open(&path).unwrap(), None).unwrap();
        assert_color_image_matches_rgba(&ui_img, &decoded);
    }

    #[test]
    fn w53_m29yu_exif_orientation_preserves_decode_limits() {
        use image::metadata::Orientation;
        assert_eq!(oriented_dimensions((6, 4), Orientation::NoTransforms), (6, 4));
        assert_eq!(oriented_dimensions((6, 4), Orientation::Rotate180), (6, 4));
        assert_eq!(oriented_dimensions((6, 4), Orientation::FlipHorizontal), (6, 4));
        assert_eq!(oriented_dimensions((6, 4), Orientation::FlipVertical), (6, 4));
        assert_eq!(oriented_dimensions((6, 4), Orientation::Rotate90), (4, 6));
        assert_eq!(oriented_dimensions((6, 4), Orientation::Rotate270), (4, 6));
        assert_eq!(oriented_dimensions((6, 4), Orientation::Rotate90FlipH), (4, 6));
        assert_eq!(oriented_dimensions((6, 4), Orientation::Rotate270FlipH), (4, 6));
        // 90/270 dimension swap preserves MAX_SHOT_DIM and MAX_RGBA limits identically.
        assert_eq!(raster_len(2160, 3840), raster_len(3840, 2160));
        assert_eq!(raster_len(MAX_SHOT_DIM, 1), raster_len(1, MAX_SHOT_DIM));
        assert_eq!(raster_len(1, MAX_SHOT_DIM + 1), Err(CropError::InvalidSelection));
        assert_eq!(raster_len(3000, 4000), Err(CropError::TooLarge));
    }

    #[test]
    fn m46u_rotated_reverse_crop_cancels_old_dpi_release_and_uses_oriented_pixels() {
        use super::super::{
            CropSurface, apply_crop_drag, crop_screen_rect, fit_crop_canvas, full_crop_rect,
        };
        use egui::{Event, Id, LayerId, Order, Rect, TouchDeviceId, TouchId, TouchPhase, pos2, vec2};

        let raw = asymmetric_opaque_rgba();
        let source = encode_png_with_exif(&raw, Some(exif_orientation_chunk(6)));
        let oriented = decode_pixels(&source).unwrap();
        let size = oriented.dimensions();
        assert_eq!(size, (4, 6));
        assert_eq!(oriented.get_pixel(0, 0), raw.get_pixel(0, 3));
        let layer = LayerId::new(Order::Foreground, Id::new("rotated-crop"));
        let surface = |origin, width, height, pixels_per_point| {
            let area = Rect::from_min_size(origin, vec2(width, height));
            let canvas = fit_crop_canvas(area, size).unwrap();
            CropSurface { canvas, hit: canvas, pixels_per_point, layer }
        };
        let first = surface(pos2(30.125, 51.75), 247.7, 137.9, 1.0);
        let reopened = surface(pos2(60.875, 71.375), 214.4, 101.25, 1.5);
        assert!(first.canvas.width() < 247.7 && reopened.canvas.width() < 214.4);
        let touch = |id, phase, pos| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
        };
        let owner = |_| Some(layer);
        let mut rect = full_crop_rect(size);
        let mut drag = None;
        let mut drained = false;
        let provisional = CropRect { x: 1, y: 1, width: 2, height: 3 };
        let before = crop_screen_rect(size, provisional, first.canvas);
        assert!(apply_crop_drag(
            size, &mut rect, &mut drag, &mut drained, Some(first),
            &[touch(7, TouchPhase::Start, before.max), touch(7, TouchPhase::Move, before.min)],
            false, true, false, owner,
        ));
        assert_eq!(rect, provisional);

        // Layout/DPI replacement retires the held drag even if its Up is
        // delivered in the replacement surface's first frame.
        assert!(apply_crop_drag(
            size, &mut rect, &mut drag, &mut drained, Some(reopened),
            &[touch(7, TouchPhase::End, before.min)],
            false, false, false, owner,
        ));
        assert_eq!(rect, full_crop_rect(size));
        assert!(drag.is_none() && !drained);

        let expected = CropRect { x: 2, y: 3, width: 1, height: 2 };
        let projected = crop_screen_rect(size, expected, reopened.canvas);
        assert!(apply_crop_drag(
            size, &mut rect, &mut drag, &mut drained, Some(reopened),
            &[touch(8, TouchPhase::Start, projected.max), touch(8, TouchPhase::Move, projected.min),
              touch(8, TouchPhase::End, projected.min)],
            false, false, false, owner,
        ));
        assert_eq!(rect, expected);
        assert!(drag.is_none());

        let pixels = crop_pixels(&oriented, rect).unwrap();
        assert_eq!(small_preview(&pixels), pixels);
        let decoded = decode_pixels(&encode_pixels(&pixels).unwrap()).unwrap();
        assert_eq!(decoded.dimensions(), (1, 2));
        // EXIF 6: oriented (x, y) came from raw (y, raw_height - 1 - x).
        assert_eq!(decoded.get_pixel(0, 0), raw.get_pixel(3, 1));
        assert_eq!(decoded.get_pixel(0, 1), raw.get_pixel(4, 1));
        assert_eq!(decode_pixels(&source).unwrap(), oriented);
    }
}
