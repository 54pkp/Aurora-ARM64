//! A private recording stays in the authenticated root gallery. No pathname
//! reaches the codec. A selected tile, thumbnail or initialized decoder is
//! never treated as a rendered movie frame.
use super::*;
use std::os::unix::fs::MetadataExt;
use std::time::Instant;

use crate::bigpicture::focus::Dir;
use crate::bigpicture::steam_ui::primitives::{
    compute_sp_slider_geometry, paint_sp_slider_track, visible_selection_pointer,
};

use super::recording::RecordingAssetContainer;

fn preview_container(path: &Path) -> Option<RecordingAssetContainer> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("mp4") {
        Some(RecordingAssetContainer::Mp4)
    } else if ext.eq_ignore_ascii_case("mkv") {
        Some(RecordingAssetContainer::Matroska)
    } else {
        None
    }
}

fn receipt_matches(
    asset: &recording::RecordingAssetReceipt,
    owner: u64,
    app: AppId,
    path: &Path,
) -> bool {
    owner != 0
        && asset.scope.account == owner
        && (app == 0 || asset.scope.app_id == app)
        && asset.path.as_path() == path
        && preview_container(path) == Some(asset.container)
}

fn admitted(provider: bool, consumer: bool, owned: bool) -> bool {provider && consumer && owned}

fn managed_preview(container: RecordingAssetContainer, len: u64, range: Option<ClipTrimRangeMs>) -> bool {
    container == RecordingAssetContainer::Matroska
        && range.map_or(len > video::LOCAL_MAX_BYTES, |range| range.start_ms < range.end_ms)
}

fn preview_size_allowed(container: RecordingAssetContainer, len: u64, range: Option<ClipTrimRangeMs>) -> bool {
    if range.is_some_and(|range| range.start_ms >= range.end_ms) { return false; }
    let max = if managed_preview(container, len, range) { video::LOCAL_MANAGED_MAX_FILE_BYTES }
        else { video::LOCAL_MAX_BYTES };
    len > 0 && len <= max && usize::try_from(len).is_ok()
}

fn can_offer_mode(album: Option<&Album>, shared: bool, range: Option<ClipTrimRangeMs>) -> bool {
    let owned=!shared && album.is_some_and(|a|a.current_kind()==Some(MediaKind::Clip)
        && a.sources.get(a.at)==Some(&EntrySource::Recordings)
        && a.selected_id.is_some() && a.inspected.is_some()
        // A production Recordings entry already comes from the owner's index.
        // Session::open still verifies the unique current receipt and held FD.
        && a.names.get(a.at).and_then(|name| preview_container(Path::new(name)))
            .zip(a.current_size_bytes()).is_some_and(|(container,len)| preview_size_allowed(container,len,range)));
    admitted(video::local_decode_available(),true,owned)
}

pub(super) fn can_offer(album: Option<&Album>, shared: bool) -> bool {
    can_offer_mode(album, shared, None)
}

pub(super) fn can_offer_selection(album: Option<&Album>, shared: bool, range: ClipTrimRangeMs) -> bool {
    can_offer_mode(album, shared, Some(range))
}

pub(super) fn disabled_reason()->&'static str {t!("Unavailable")}

// Index content changes when any capture is published. Keep that version
// separate from directory identity/permissions and A's immutable publication.
const INITIAL_CHECK_LIMIT: Duration = Duration::from_secs(8);
const RECHECK_LIMIT: Duration = Duration::from_secs(2);
const SETTLE: Duration = Duration::from_millis(30);
static RECHECK_BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    dev: u64,
    ino: u64,
    uid: u32,
    gid: u32,
    mode: u32,
}
impl Identity {
    fn of(m: &std::fs::Metadata) -> Self {
        Self { dev: m.dev(), ino: m.ino(), uid: m.uid(), gid: m.gid(), mode: m.mode() }
    }

    fn owned(self, forbidden: u32) -> bool {
        self.uid == recording_trim_uid() && self.mode & forbidden == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Version(u64, i64, i64, i64, i64);
impl Version {
    fn of(m: &std::fs::Metadata) -> Self {
        Self(m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileSeal(Identity, Version);
impl FileSeal {
    fn of(m: &std::fs::Metadata) -> Option<Self> {
        m.is_file().then(|| Self(Identity::of(m), Version::of(m)))
    }

    fn read(path: &Path) -> Option<Self> {
        Self::of(&std::fs::symlink_metadata(path).ok()?)
    }
}

fn directory(path: &Path) -> Option<(Identity, Version)> {
    let m = std::fs::symlink_metadata(path).ok()?;
    m.is_dir().then(|| (Identity::of(&m), Version::of(&m)))
}

struct Publication {
    root: PathBuf,
    ancestors: Vec<(PathBuf, Identity)>,
    index: PathBuf,
    index_id: Identity,
    manifest: PathBuf,
    manifest_seal: FileSeal,
    file: File,
    source_seal: FileSeal,
    asset: recording::RecordingAssetReceipt,
}

impl Publication {
    fn pin(root: &Path, root_fd: &File, source_file: File, asset: recording::RecordingAssetReceipt,
        range: Option<ClipTrimRangeMs>) -> Option<Self> {
        if !root.is_absolute() || root.components().any(|c| c == Component::ParentDir)
            || asset.scope.account == 0 || asset.job_id == 0 || asset.path.parent() != Some(root)
        {
            return None;
        }
        let root_meta = root_fd.metadata().ok()?;
        if !root_meta.is_dir() || directory(root)?.0 != Identity::of(&root_meta) {
            return None;
        }
        let ancestors = root.ancestors()
            .map(|p| Some((p.to_owned(), directory(p)?.0)))
            .collect::<Option<Vec<_>>>()?;
        // The first ancestor is the gallery's open root, not just its pathname.
        if ancestors.first()?.1 != Identity::of(&root_meta) {
            return None;
        }
        let index = root.join(".assets-v1");
        let (index_id, _) = directory(&index)?;
        let manifest = index.join(format!("{}-{}.json", asset.scope.account, asset.job_id));
        let manifest_seal = FileSeal::read(&manifest)?;
        let source_seal = FileSeal::of(&source_file.metadata().ok()?)?;
        if !index_id.owned(0o077) || !manifest_seal.0.owned(0o077)
            || !source_seal.0.owned(0o022)
            || !preview_size_allowed(asset.container, source_seal.1.0, range)
        {
            return None;
        }
        let p = Self {
            root: root.to_owned(), ancestors, index, index_id, manifest, manifest_seal,
            file: source_file, source_seal, asset,
        };
        p.current_version()?;
        Some(p)
    }

    // Only cheap metadata at frame time. Permission/identity loss is not a
    // recoverable index-version change. The same pinned FD remains in use.
    fn current_version(&self) -> Option<Version> {
        if self.ancestors.iter().any(|(p, id)| directory(p).map(|v| v.0) != Some(*id))
            || FileSeal::read(&self.manifest) != Some(self.manifest_seal)
            || FileSeal::read(&self.asset.path) != Some(self.source_seal)
            || FileSeal::of(&self.file.metadata().ok()?) != Some(self.source_seal)
        {
            return None;
        }
        let (id, version) = directory(&self.index)?;
        (id == self.index_id).then_some(version)
    }

    fn verify(&self, deadline: Instant, cancelled: &AtomicBool) -> Option<Version> {
        self.verify_with(deadline, cancelled, || {
            recording::owned_recording_asset(&self.root, self.asset.scope.account, &self.asset.path)
        })
    }

    // The same proof is required for first playback and for every new version.
    // A staged publication can move the version during a scan, but cannot
    // refresh the deadline or change the required original receipt.
    fn verify_with(
        &self, deadline: Instant, cancelled: &AtomicBool,
        mut owned: impl FnMut() -> Option<recording::RecordingAssetReceipt>,
    ) -> Option<Version> {
        let live = || !cancelled.load(Ordering::Acquire) && Instant::now() < deadline;
        while live() {
            let before = self.current_version()?;
            let receipt = owned();
            let after = self.current_version()?;
            if !live() {
                return None;
            }
            if before == after {
                return (receipt.as_ref() == Some(&self.asset)).then_some(before);
            }
            std::thread::sleep(SETTLE.min(deadline.saturating_duration_since(Instant::now())));
        }
        None
    }
}

/// Hash the exact forward-only view supplied by the managed decoder. An
/// early EOF, extra bytes (including after a full expected length), error,
/// expired lease, or changed actor must never produce an initial receipt.
fn verify_stream_digest(reader: &mut dyn std::io::Read, expected_len: u64, expected_digest: &str,
    mut live: impl FnMut() -> bool) -> bool {
    use sha2::{Digest, Sha256};
    let mut scratch = [0u8; 64 * 1024];
    let mut digest = Sha256::new();
    let mut length = 0u64;
    loop {
        if !live() { return false; }
        let Ok(n) = reader.read(&mut scratch) else { return false; };
        if !live() || n > scratch.len() { return false; }
        if n == 0 { break; }
        let Some(next) = length.checked_add(n as u64).filter(|len| *len <= expected_len) else { return false; };
        length = next;
        digest.update(&scratch[..n]);
    }
    length == expected_len && format!("{:x}", digest.finalize()) == expected_digest && live()
}

struct RecheckPermit;
impl RecheckPermit {
    fn acquire() -> Option<Self> {
        RECHECK_BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok().map(|_| Self)
    }
}
impl Drop for RecheckPermit {
    fn drop(&mut self) {
        RECHECK_BUSY.store(false, Ordering::Release);
    }
}

struct Recheck {
    deadline: Instant,
    job: std::thread::JoinHandle<Option<Version>>,
}
impl Recheck {
    fn start(publication: Arc<Publication>, cancelled: Arc<AtomicBool>, lease: video::LocalPlayback,
        deadline: Instant, ctx: &egui::Context) -> Option<Self> {
        Self::spawn(deadline, ctx, Arc::clone(&cancelled), move || {
            // A blocked publication read still owns this native channel. Its
            // last reference retires naturally even if nobody visits Media again.
            let _lease = lease;
            publication.verify(deadline, &cancelled)
        })
    }
    fn spawn(deadline: Instant, ctx: &egui::Context, cancelled: Arc<AtomicBool>,
        verify: impl FnOnce() -> Option<Version> + Send + 'static) -> Option<Self> {
        let permit = RecheckPermit::acquire()?;
        let ctx = ctx.clone();
        let job = std::thread::Builder::new().name("local-media-recheck".into()).spawn(move || {
            let _permit = permit;
            let verified = verify();
            // Closing already requests the return frame. A retired publication
            // scan cannot schedule another player refresh, whatever it returned.
            if !cancelled.load(Ordering::Acquire) {
                ctx.request_repaint();
            }
            verified
        }).ok()?;
        Some(Self { deadline, job })
    }
}

struct InitialCheck {
    deadline: Instant,
    receipt: std::sync::mpsc::Receiver<Version>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaybackNotice {
    CheckTimedOut,
    SourceChanged,
    CheckUnavailable,
    DecodeFailed,
}

impl PlaybackNotice {
    fn description(self) -> &'static str {
        match self {
            Self::CheckTimedOut => t!("request timed out"),
            Self::SourceChanged => t!("Recording scope changed or expired"),
            Self::CheckUnavailable => t!("Clip playback worker stopped unexpectedly"),
            Self::DecodeFailed => "",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Authorization {
    Pending,
    Ready,
    Revoked(PlaybackNotice),
}

fn proof_before_deadline(now: Instant, deadline: Instant) -> Result<(), PlaybackNotice> {
    if now < deadline { Ok(()) } else { Err(PlaybackNotice::CheckTimedOut) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameProof {
    ticket: u64,
    decode_epoch: u64,
    verified: Version,
}

impl FrameProof {
    fn from_frame(frame: &video::LocalDecodedFrame, verified: Version) -> Self {
        Self { ticket: frame.ticket, decode_epoch: frame.decode_epoch, verified }
    }
}

// Index-version reproof is not permission to reuse an uploaded picture or
// a paused PCM sink. Keep only the same session's already authorized anchor
// and requested transport, separate from the old frame/gesture evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProofTransport { Playing, Paused, Ended }

impl ProofTransport {
    fn capture(paused: bool, ended: bool, pending_play: bool, held_eof: bool,
        positioned_after_eof: bool) -> Self
    {
        if held_eof { Self::Ended }
        else if pending_play { Self::Playing }
        else if ended && !positioned_after_eof { Self::Ended }
        else if paused { Self::Paused }
        else { Self::Playing }
    }
}

#[derive(Clone, Copy, Debug)]
struct ProofRetirement {
    transport: ProofTransport,
    anchor: f64,
    retired_epoch: Option<u64>,
    seek_issued: bool,
}

impl ProofRetirement {
    fn new(transport: ProofTransport, anchor: f64, retired_epoch: Option<u64>) -> Option<Self> {
        (anchor.is_finite() && anchor >= 0.0).then_some(Self {
            transport, anchor, retired_epoch, seek_issued: false,
        })
    }

    fn retain_epoch(&mut self, epoch: Option<u64>) {
        self.retired_epoch = self.retired_epoch.max(epoch);
    }

    fn accepts(self, ticket: u64, frame: &video::LocalDecodedFrame) -> bool {
        self.seek_issued && ticket != 0 && frame.ticket == ticket && frame.sequence != 0
            && self.retired_epoch.is_none_or(|old| frame.decode_epoch > old)
            && frame.pts_seconds.is_finite() && frame.pts_seconds >= 0.0
    }
}

// Navigation can retire a loading player before any decoded frame exists.
// Scope the Back gesture to this exact session and painted geometry instead
// of inventing a FrameProof or accepting the preceding layout's egui release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BackView {
    ticket: u64,
    selection: bool,
    geometry: TimelineGeometry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RailInput {
    Pointer,
    Keys,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RailView {
    proof: FrameProof,
    geometry: TimelineGeometry,
    duration_bits: u64,
    seek_window: Option<SeekWindow>,
}

#[derive(Clone, Copy, Debug)]
struct RailDraft {
    view: RailView,
    input: RailInput,
    target: f64,
}

impl RailDraft {
    fn current(self, view: Option<RailView>) -> Option<Self> {
        (view == Some(self.view)).then_some(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OrdinarySeek {
    position: f64,
    pause_before_seek: bool,
}

#[derive(Clone, Copy)]
struct RailRange {
    position: f64,
    duration: f64,
}

impl RailRange {
    fn from_readback(position: f64, duration: f64) -> Option<Self> {
        if !duration.is_finite() || duration <= 0.0 || !position.is_finite() {
            return None;
        }
        Some(Self { position: position.clamp(0.0, duration), duration })
    }

    fn from_presented(pts: f64, duration: f64, terminal: Option<f64>) -> Option<Self> {
        if !pts.is_finite() || pts < 0.0 || !duration.is_finite() || duration <= 0.0
            || pts > duration { return None; }
        // The actual local terminal clock is independent of the container's
        // nominal duration; a short final picture/audio tail must not be
        // promoted to a fabricated full-duration timestamp.
        let position = terminal.unwrap_or(pts);
        if !position.is_finite() || position < pts || position > duration { return None; }
        Self::from_readback(position, duration)
    }

    fn pointer_target(self, axis: Rect, x: f32) -> Option<f64> {
        Some(timeline_fraction(axis, x)? * self.duration)
    }

    fn shifted(self, base: f64, seconds: f64) -> f64 {
        (base + seconds).clamp(0.0, self.duration)
    }

    fn edit_step(self, is_seek: bool) -> f64 {
        // Keep a usable keyboard step even when the entire selection is
        // shorter than a video frame. Volume retains its existing step.
        let minimum = if is_seek { 0.000_001 } else { 0.1 };
        (self.duration / 40.0).clamp(minimum, 30.0)
    }

    fn seek_request(self, requested: f64, status: video::Status) -> Option<OrdinarySeek> {
        requested.is_finite().then(|| OrdinarySeek {
            position: self.seek_position(requested),
            // Natural EOF stops the clock without setting Player's paused flag.
            // Positioning after the displayed Play action is not a Play action.
            pause_before_seek: status == video::Status::Ended,
        })
    }

    fn seek_position(self, requested: f64) -> f64 {
        // The slider's endpoint is exclusive for decode. Keep the
        // request one native PTS tick inside, just as local seek does
        // for the nominal duration.
        requested.clamp(0.0, (self.duration - 0.000_001).max(0.0))
    }
}

#[derive(Clone, Copy)]
struct ProvedPlaybackTail {
    verified: Version,
    nominal_bits: u64,
    end: f64,
}

impl ProvedPlaybackTail {
    fn ordinary_timeline(
        witness: &mut Option<Self>, verified: Version, pts: f64, nominal: f64,
        terminal: Option<f64>, decoded_end: Option<f64>,
    ) -> Option<RailRange> {
        let rail = Self::timeline(witness, verified, pts, nominal, terminal)?;
        // A new submitted picture can prove a different drained-video bound
        // after a seek. Compare that bound to the current source duration,
        // not the previous EOF's shortened rail. It is not a new EOF or PTS.
        if terminal.is_none()
            && let Some(end) = decoded_end.filter(|end| end.is_finite()
                && *end > 0.0 && *end >= rail.position && *end <= nominal)
        {
            if witness.is_some_and(|old| old.end != end) { *witness = None; }
            return Some(RailRange { duration: end, ..rail });
        }
        Some(rail)
    }

    fn timeline(
        witness: &mut Option<Self>,
        verified: Version,
        pts: f64,
        nominal: f64,
        terminal: Option<f64>,
    ) -> Option<RailRange> {
        // A changed source/window invalidates its predecessor even when the
        // first picture no longer fits the refreshed nominal duration.
        if witness.is_some_and(|old| old.verified != verified || old.nominal_bits != nominal.to_bits()) {
            *witness = None;
        }
        let presented = RailRange::from_presented(pts, nominal, terminal)?;
        if let Some(end) = terminal.filter(|end| *end > 0.0) {
            *witness = Some(Self { verified, nominal_bits: nominal.to_bits(), end });
        }
        if let Some(tail) = *witness {
            if presented.position <= tail.end {
                // Keep the actual decoded end through seek/replay of this
                // same verified source. Container duration may include a
                // tail for which the decoder has no picture.
                return RailRange::from_readback(presented.position, tail.end);
            }
            *witness = None;
        }
        Some(presented)
    }
}

fn playback_readback_ms(seconds: f64, duration: f64) -> String {
    if !seconds.is_finite() || seconds<0.0 || !duration.is_finite() || duration<=0.0 {
        return "–:–".into();
    }
    // Frame PTS retain their original precision for the half-open gate;
    // display truncates only after correcting binary float roundoff at
    // actual microsecond boundaries.
    let ms=((seconds.min(duration)*1_000_000.0).round() as u64)/1000;
    if duration<1.0 || ms%1000!=0 { format_trim_ms(ms) }
    else { playback_whole_seconds(ms / 1000) }
}

// Use the very same corrected millisecond readback for the whole-second
// branch. Flooring the pre-roundoff f64 could display one second earlier.
fn playback_whole_seconds(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
fn playback_time(seconds: f64) -> String {
    playback_whole_seconds(seconds.floor() as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonIntent {
    Pause,
    Play,
    Replay,
    SkipBack,
    SkipForward,
    Mute { was_muted: bool },
    SelectionMuted,
    SelectionSound,
}

impl ButtonIntent {
    fn transport(paused: bool, ended: bool) -> Self {
        if ended { Self::Replay } else if paused { Self::Play } else { Self::Pause }
    }

    fn uses_ordinary_seek_window(self) -> bool {
        matches!(self, Self::Pause | Self::Play | Self::Replay | Self::SkipBack | Self::SkipForward)
    }

    fn slot(self) -> usize {
        match self {
            Self::Pause | Self::Play | Self::Replay => 0,
            Self::SkipBack => 1,
            Self::SkipForward => 2,
            Self::Mute { .. } => 5,
            Self::SelectionMuted => 9,
            Self::SelectionSound => 10,
        }
    }
}

/// A new playback phase or seekable window can arrive without a new frame epoch.
/// Current PTS is not part of the identity: ordinary picture advancement is allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SeekWindow {
    transport: ButtonIntent,
    nominal_bits: u64,
    rail_bits: Option<u64>,
}

impl SeekWindow {
    fn new(transport: ButtonIntent, nominal: f64, timeline: Option<RailRange>) -> Self {
        Self {
            transport,
            nominal_bits: nominal.to_bits(),
            rail_bits: timeline.map(|range| range.duration.to_bits()),
        }
    }
}

struct OrdinaryReadback {
    timeline: Option<RailRange>,
    window: SeekWindow,
}

impl OrdinaryReadback {
    fn from_submitted(
        player: &video::Player,
        tail: &mut Option<ProvedPlaybackTail>,
        presented: Option<(FrameProof, f64, Option<f64>)>,
        held_eof: bool,
    ) -> Self {
        let nominal = player.duration();
        let ended = player.status() == video::Status::Ended;
        let terminal = ended.then(|| player.position());
        let timeline = presented.and_then(|(proof, pts, end)| {
            ProvedPlaybackTail::ordinary_timeline(tail, proof.verified, pts, nominal, terminal, end)
        });
        // Reproof seeks a paused picture, not the terminal audio clock.
        // Preserve Replay as an obligation without inventing an EOF timestamp.
        let window = SeekWindow::new(ButtonIntent::transport(player.is_paused(), ended || held_eof), nominal, timeline);
        Self { timeline, window }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ButtonView {
    proof: FrameProof,
    intent: ButtonIntent,
    rect: Rect,
    seek_window: Option<SeekWindow>,
}

#[derive(Default)]
struct ButtonGesture {
    shown: Option<(u64, ButtonView)>,
    held: Option<(ButtonView, Option<Id>, Option<TimelineTouch>)>,
}

impl ButtonGesture {
    fn continues(&self, frame: u64, view: Option<ButtonView>) -> bool {
        self.shown.zip(view).is_some_and(|((old_frame, old), view)|
            old_frame.checked_add(1) == Some(frame) && old == view)
    }

    fn observe(
        &mut self,
        frame: u64,
        view: Option<ButtonView>,
        sample: TimelinePointerSample,
        pointer: (bool, bool),
        focus_before: Option<Id>,
        focus_after: Option<Id>,
    ) -> Option<ButtonIntent> {
        let previous = self.shown.take();
        let held = self.held.take();
        let view = view.filter(|_| sample.live)?;
        self.shown = Some((frame, view));
        let (clicked, down_on) = pointer;
        // Egui targets the last registered widget. The new poll may already
        // have changed its meaning before we first observe a physical down.
        let continuous = previous.is_some_and(|(old_frame, old)| {
            old_frame.checked_add(1) == Some(frame) && old == view
        });
        if !continuous { return None; }
        // Egui's emulated primary pointer does not identify the physical
        // contact. Keep the visible hit witness and bind it to raw touch,
        // as the rails and Back do.
        let contact = if sample.pressed {
            if held.is_some() || (sample.touch.is_some() && !sample.touch_start) {
                return None;
            }
            sample.touch
        } else {
            let (_, _, contact) = held.filter(|(old, focus, _)| *old == view && *focus == focus_before)?;
            let same = match contact {
                Some(expected) => !sample.touch_start
                    && (sample.touch == Some(expected) || sample.down && sample.touch.is_none()),
                None => sample.touch.is_none(),
            };
            if !same { return None; }
            contact
        };
        if clicked {
            let released = match contact {
                Some(expected) => sample.touch == Some(expected) && sample.touch_end,
                None => sample.touch.is_none(),
            };
            released.then_some(view.intent)
        } else {
            if down_on {
                self.held = Some((view, focus_after, contact));
            }
            None
        }
    }
}

#[derive(Clone, Copy)]
enum PlaybackAction {
    Button(ButtonIntent),
    Seek(f64),
    Volume(f32),
    Back,
}

impl PlaybackAction {
    fn uses_ordinary_seek_window(self) -> bool {
        match self {
            Self::Seek(_) => true,
            Self::Button(intent) => intent.uses_ordinary_seek_window(),
            Self::Volume(_) | Self::Back => false,
        }
    }

    fn receipt_current(
        self, presented: Option<FrameProof>, latest: Option<FrameProof>,
        window: SeekWindow, latest_window: Option<SeekWindow>,
    ) -> bool {
        presented.is_some() && presented == latest
            && (!self.uses_ordinary_seek_window() || latest_window == Some(window))
    }
}

/// This keeps only navigation intent while a current session has no verified
/// picture. It never preserves a draft, gesture or a press across the gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlayerExit {
    Back,
    DecoderFailure(PlaybackNotice),
}

fn player_exit(action: Option<PlaybackAction>, failure: Option<PlaybackNotice>) -> Option<PlayerExit> {
    if matches!(action, Some(PlaybackAction::Back)) {
        Some(PlayerExit::Back)
    } else {
        failure.map(PlayerExit::DecoderFailure)
    }
}

#[derive(Default)]
struct RailFocusRecovery(Option<Id>);

impl RailFocusRecovery {
    fn observe<const N: usize>(
        &mut self, current: Option<Id>, back: Id, rails: [(Id, bool); N],
        waiting: bool, defer: bool, navigated: bool,
    ) -> Option<Id> {
        if navigated || current.is_some_and(|id| id != back && !rails.iter().any(|(rail, _)| *rail == id)) {
            self.0 = None;
            return None;
        }
        if waiting {
            if let Some(rail) = current.filter(|id| rails.iter().any(|(rail, _)| rail == id)) {
                self.0 = Some(rail);
            }
            return None;
        }
        if defer { return None; }
        let target = self.0.take()?;
        (current.is_none_or(|id| id == back || id == target)
            && rails.iter().any(|(id, visible)| *id == target && *visible)).then_some(target)
    }
}

/// Navigation only, bound to the exact successor of a committed transport command.
#[derive(Default)]
struct TransportFocusRecovery(Option<(Id, FrameProof)>);

fn transport_successor_slot(action: PlaybackAction, selection: bool) -> Option<usize> {
    let PlaybackAction::Button(intent @ (ButtonIntent::Pause | ButtonIntent::Replay
        | ButtonIntent::SkipBack | ButtonIntent::SkipForward)) = action else { return None; };
    Some(if selection && intent.slot() == 0 { 9 } else { intent.slot() })
}

impl TransportFocusRecovery {
    fn arm(&mut self, id: Id, shown: FrameProof, epoch: Option<u64>) {
        self.0 = epoch.filter(|epoch| Some(*epoch) == shown.decode_epoch.checked_add(1))
            .map(|decode_epoch| (id, FrameProof { decode_epoch, ..shown }));
    }

    fn observe(
        &mut self, focus: &mut crate::bigpicture::focus::Focus, back: Id,
        live: Option<FrameProof>, painted: Option<FrameProof>, abandon: bool, defer: bool,
        visible: impl FnOnce(Id) -> bool,
    ) {
        let Some((target, expected)) = self.0 else { return; };
        if abandon || live != Some(expected) || painted.is_some_and(|proof| proof != expected)
            || focus.current.is_some_and(|id| id != back && id != target)
        {
            self.0 = None;
            return;
        }
        // Back can be the automatic fallback. An A aimed at that fallback
        // during recovery isn't explicit navigation. B and pointer Back still
        // use the normal close paths; a direction also yields ownership.
        focus.take_press();
        if painted.is_none() || defer { return; }
        self.0 = None;
        if visible(target) { restore_focus(focus, target); }
    }
}

fn matching_player_return(
    anchor: &MediaAssetReturn, scope: &(u64, AppId, PathBuf), login_epoch: u64,
    visit: u64, path: &Path, stamp: FileStamp,
) -> bool {
    anchor.current(Some(scope), login_epoch, visit) && anchor.path.as_path() == path && anchor.stamp == stamp
}

/// A selection preview is not ordinary playback, nor a substitute for the
/// trim modal's independent endpoint review. It owns the exact draft key.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectionPreview {
    key: TrimReviewKey,
    launch_epoch: u64,
    draft_instance: u64,
}

fn selection_contains(range: ClipTrimRangeMs, seconds: f64) -> bool {
    seconds.is_finite() && range.start_ms<range.end_ms
        && seconds>=range.start_ms as f64/1000.0 && seconds<range.end_ms as f64/1000.0
}

fn selection_frame_allowed(range: ClipTrimRangeMs, ticket: u64, frame_ticket: u64,
    authorized: bool, pts: f64) -> bool {
    authorized && ticket != 0 && frame_ticket == ticket && selection_contains(range, pts)
}

fn selection_must_stop(range: ClipTrimRangeMs, ticket: u64, clock: f64, ended: bool,
    frame: Option<(u64, f64)>, authorized: bool) -> bool
{
    ended || !selection_contains(range, clock)
        || frame.is_some_and(|(frame_ticket, pts)| !selection_frame_allowed(range,
            ticket, frame_ticket, authorized, pts))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionStep {
    Continue,
    HoldEnd,
    Close,
}

fn selection_step(range: ClipTrimRangeMs, ticket: u64, clock: f64, ended: bool,
    frame: Option<(u64, f64)>, authorized: bool, played: bool) -> SelectionStep
{
    // Native selection bounds use integral microseconds. Do not overflow or
    // substitute the requested endpoint for an actual shorter decoder tail.
    let Some(end_us) = range.end_ms.checked_mul(1_000) else { return SelectionStep::Close; };
    let at_end = clock == end_us as f64 / 1e6;
    let current_picture = frame.filter(|(frame_ticket, pts)|
        selection_frame_allowed(range,ticket,*frame_ticket,authorized,*pts));
    if ended {
        // Native EOF is only published after a current-epoch submitted
        // picture; local_frame_end can fall before the container's duration.
        // Require a legal, actually decoded picture and a terminal clock
        // no earlier than that picture and no later than the selected end.
        if played && (at_end || selection_contains(range,clock))
            && current_picture.is_some_and(|(_,pts)| clock >= pts)
        {
            return SelectionStep::HoldEnd;
        }
        return SelectionStep::Close;
    }
    if at_end && played && current_picture.is_some() {
        // Let the final legal picture be submitted before native EOF.
        return SelectionStep::Continue;
    }
    if selection_must_stop(range,ticket,clock,false,frame,authorized) {
        SelectionStep::Close
    } else {
        SelectionStep::Continue
    }
}

fn selection_timeline(range: ClipTrimRangeMs, pts: f64) -> Option<RailRange> {
    if !selection_contains(range, pts) { return None; }
    let start = range.start_ms.checked_mul(1_000)?;
    let end = range.end_ms.checked_mul(1_000)?;
    // Input is the submitted bounded picture, never the interpreter's seek
    // draft, nominal source clock or exclusive EOF. Keep microsecond precision.
    let picture = ((pts * 1e6).round() as u64).clamp(start, end - 1);
    RailRange::from_readback((picture - start) as f64 / 1e6, (end - start) as f64 / 1e6)
}

// A proved decoder terminal can precede the nominal trim endpoint. It is
// evidence for the seek window, not a new presented PTS or an edit to the
// selected source interval. The witness lives only in this verified session.
fn selection_readback(
    witness: &mut Option<ProvedPlaybackTail>, verified: Version,
    range: ClipTrimRangeMs, pts: f64, terminal: Option<f64>,
) -> Option<RailRange> {
    let picture = selection_timeline(range, pts)?;
    let start = range.start_ms.checked_mul(1_000)?;
    let end = range.end_ms.checked_mul(1_000)?;
    let terminal = terminal
        .filter(|terminal| terminal.is_finite() && *terminal >= pts
            && *terminal <= end as f64 / 1e6)
        .and_then(|terminal| ((terminal * 1e6).round() as u64).checked_sub(start))
        .map(|elapsed| elapsed as f64 / 1e6)
        .filter(|elapsed| *elapsed > 0.0 && *elapsed >= picture.position
            && *elapsed <= picture.duration);
    let bounded = ProvedPlaybackTail::timeline(
        witness, verified, picture.position, picture.duration, terminal,
    )?;
    Some(RailRange { position: picture.position, ..bounded })
}

// Translating controls stays independent of player/decoder time. A skip
// while playing may resume muted; an EOF seek is positioning, not Replay.
fn selection_position_request(action: PlaybackAction, transport: ButtonIntent, rail: RailRange)
    -> Option<(f64, bool)>
{
    let resume = transport == ButtonIntent::Pause;
    match action {
        PlaybackAction::Seek(target) if target.is_finite() => Some((rail.seek_position(target), resume)),
        PlaybackAction::Button(ButtonIntent::SkipBack) => Some((rail.seek_position(rail.position - 5.0), resume)),
        PlaybackAction::Button(ButtonIntent::SkipForward) => Some((rail.seek_position(rail.position + 5.0), resume)),
        PlaybackAction::Button(ButtonIntent::Pause) if resume => Some((rail.position, false)),
        PlaybackAction::Button(ButtonIntent::Replay) if transport == ButtonIntent::Replay => Some((0.0, true)),
        _ => None,
    }
}

// Only the admitted explicit button can restart audio or emit this notice.
fn selection_sound_request(action: PlaybackAction, enable: impl FnOnce() -> bool)
    -> Option<Result<(), &'static str>>
{
    matches!(action, PlaybackAction::Button(ButtonIntent::SelectionSound)).then(|| {
        if enable() { Ok(()) } else { Err(t!("Selection audio unavailable")) }
    })
}

fn selection_sound_label(sound: bool, held_eof: bool, current_picture: bool, sound_available: bool) -> &'static str {
    if sound && !held_eof { t!("Preview selection (with sound)") }
    else if current_picture && !sound_available { t!("Selection audio unavailable") }
    else { t!("Play selection with sound") }
}

/// Tracks one explicit `SelectionSound` request in this session so an
/// asynchronous worker retirement to `!active && !available` notifies once
/// before `HoldEnd`, user pause/seek, reproof or close, without leaking across
/// close/reopen/source switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SelectionSoundNotice {
    pending_epoch: Option<u64>,
    reported: bool,
}

impl SelectionSoundNotice {
    fn arm(&mut self, epoch: Option<u64>) {
        self.pending_epoch = epoch.filter(|_| !self.reported);
    }

    fn clear(&mut self) {
        self.pending_epoch = None;
    }

    fn observe(
        &mut self,
        current_epoch: Option<u64>,
        active: bool,
        available: bool,
        suppressed: bool,
    ) -> Option<&'static str> {
        let expected = self.pending_epoch?;
        if suppressed || current_epoch != Some(expected) {
            self.pending_epoch = None;
            return None;
        }
        if active {
            return None;
        }
        self.pending_epoch = None;
        if !available && !self.reported {
            self.reported = true;
            Some(t!("Selection audio unavailable"))
        } else {
            None
        }
    }
}

fn selection_seek_target(range: ClipTrimRangeMs, relative: f64) -> Option<f64> {
    if !relative.is_finite() || range.start_ms >= range.end_ms { return None; }
    let start = range.start_ms.checked_mul(1_000)?;
    let end = range.end_ms.checked_mul(1_000)?;
    let offset = ((relative.max(0.0) * 1e6).round() as u64).min(end - start - 1);
    let target = (start + offset) as f64 / 1e6;
    selection_contains(range, target).then_some(target)
}

impl SelectionPreview {
    fn owns_draft(&self, active: Option<(u64, &TrimReviewKey)>) -> bool {
        active == Some((self.draft_instance, &self.key))
    }

    fn draft_binding(g: &Gallery) -> Option<(u64, TrimReviewKey)> {
        let draft = g.trim.as_ref()?;
        Some((draft.draft_instance, draft.review_key()?))
    }

    fn owns_current_draft(&self, g: &Gallery) -> bool {
        let binding = Self::draft_binding(g);
        self.owns_draft(binding.as_ref().map(|(instance, key)| (*instance, key)))
    }

    fn matches(&self, active: Option<(u64, &TrimReviewKey)>, launch_epoch: u64,
        source_current: impl FnOnce() -> bool) -> bool
    {
        launch_epoch != 0 && self.launch_epoch == launch_epoch
            && self.owns_draft(active) && source_current()
    }

    fn selected(&self, g: &Gallery, app: &SteamApp, scope: AppId, page_epoch: u64) -> bool {
        let binding = Self::draft_binding(g);
        self.matches(binding.as_ref().map(|(instance, key)| (*instance, key)), app.state.launch_epoch,
            || trim_visit(app, scope, page_epoch).is_some()
                && self.key.current()
                && g.album.as_ref().and_then(Album::current_local_path).as_ref() == Some(&self.key.source))
    }

    fn bounds_ok(&self, seconds: f64) -> bool { selection_contains(self.key.range, seconds) }
}

// The local decoder's visibility lease uses Instant. In particular, the
// platform clock may not advance while suspended, and the ROOT need not
// paint a hidden frame before returning. Bind the player to the actual
// existing Odin wake/input observation, not to elapsed wall time.
struct PlaybackWake {
    epoch: u64,
    monitor: Option<(crate::odin_resume::Input, crate::odin_resume::InputStamp)>,
    watcher: Option<tokio::task::JoinHandle<()>>,
}

impl PlaybackWake {
    fn from_observation(epoch: u64, input: Option<crate::odin_resume::Input>) -> Option<Self> {
        let monitor = if let Some(input) = input {
            let stamp = input.stamp();
            if !input.accepts(stamp) { return None; }
            Some((input, stamp))
        } else { None };
        Some(Self { epoch, monitor, watcher: None })
    }

    fn current_at(&self, epoch: u64, input: Option<&crate::odin_resume::Input>) -> bool {
        self.epoch == epoch && match (&self.monitor, input) {
            (None, None) => true,
            (Some((original, stamp)), Some(current)) => original.receiver().same_channel(&current.receiver())
                && original.accepts(*stamp) && current.accepts(*stamp),
            _ => false,
        }
    }

    fn capture(ctx: &egui::Context) -> Option<Self> {
        let epoch = crate::odin_resume::recovery::global_wake_epoch();
        let input = ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(Id::NULL));
        let wake = Self::from_observation(epoch, input)?;
        wake.current(ctx).then_some(wake)
    }

    fn current(&self, ctx: &egui::Context) -> bool {
        let epoch = crate::odin_resume::recovery::global_wake_epoch();
        let input = ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(Id::NULL));
        self.current_at(epoch, input.as_ref())
            && epoch == crate::odin_resume::recovery::global_wake_epoch()
    }

    fn watch(&mut self, app: &SteamApp, lease: &video::LocalPlayback,
        cancelled: &Arc<AtomicBool>, ctx: &egui::Context)
    {
        let Some((input, stamp)) = self.monitor.clone() else { return; };
        let lease = lease.clone();
        let cancelled = Arc::clone(cancelled);
        let ctx = ctx.clone();
        // One existing runtime task waits for the already shared generation.
        // No second system subscription, periodic poll or device call.
        self.watcher = Some(app._rt.spawn(async move {
            wait_for_playback_boundary(input, stamp).await;
            retire_wake_once(&cancelled, || {
                lease.cancel();
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            });
        }));
    }

    fn stop_watch(&self) {
        if let Some(watcher) = &self.watcher { watcher.abort(); }
    }


}

// A transition between capture and the task's first poll must not be lost.
// Mark only this receiver's current value as seen, then check the exact
// initial stamp. Closed monitor or the next change both retire the old player.
async fn wait_for_playback_boundary(
    input: crate::odin_resume::Input, stamp: crate::odin_resume::InputStamp,
) {
    let mut receiver = input.receiver();
    let initial = *receiver.borrow_and_update();
    if initial == stamp && input.accepts(stamp) {
        let _ = receiver.changed().await;
    }
}

// Back or another explicit close already retired this exact ticket. A late
// monitor notification must not issue another wake on its behalf.
fn retire_wake_once(cancelled: &AtomicBool, retire: impl FnOnce()) {
    if !cancelled.swap(true, Ordering::AcqRel) { retire(); }
}

pub(super) struct Session {
    player: video::Player,
    lease: video::LocalPlayback,
    pub(super) origin: Id,
    origin_is_tile: bool,
    scope: (u64, AppId, PathBuf),
    view_epoch: u64,
    wake: PlaybackWake,
    uid: libc::uid_t,
    login: Login,
    stamp: FileStamp,
    identity: FileIdentity,
    publication: Arc<Publication>,
    cancelled: Arc<AtomicBool>,
    initial: Option<InitialCheck>,
    verified: Option<Version>,
    recheck: Option<Recheck>,
    reproof: Option<ProofRetirement>,
    last_submitted_epoch: Option<u64>,
    held_eof: bool,
    // A seek from Ended is positioning, even before Player::poll updates
    // the cached status to Paused. Reproof must not turn it into Replay.
    positioned_after_eof: bool,
    play_on_frame: bool,
    // The last rendered presentation or explicit authorized seek target.
    // The interpolated audio clock is not a resumable picture witness.
    resume_anchor: f64,
    proved_tail: Option<ProvedPlaybackTail>,
    selection_played: bool,
    selection_sound: SelectionSoundNotice,
    closing: Option<Instant>,
    notice: Option<PlaybackNotice>,
    seek_draft: Option<RailDraft>,
    volume_draft: Option<RailDraft>,
    seek_pointer: TimelinePointer<RailView>,
    volume_pointer: TimelinePointer<RailView>,
    rail_focus: RailFocusRecovery,
    transport_focus: TransportFocusRecovery,
    back_pointer: TimelinePointer<BackView>,
    button_gestures: [ButtonGesture; 4],
    preferred: bool,
    selection: Option<SelectionPreview>,
}

struct Login {
    account: String,
    // This State-owned fence is replaced when the client retires its login
    // state, including logout + re-login delivered between two paints.
    state: std::sync::Weak<AtomicBool>,
}
impl Login {
    fn capture(state: &client::State) -> Self {
        Self { account: state.account.clone(), state: Arc::downgrade(&state.profile_write) }
    }

    fn matches(&self, state: &client::State) -> bool {
        self.account == state.account && self.state.upgrade()
            .is_some_and(|bound| Arc::ptr_eq(&bound, &state.profile_write))
    }
}

struct RetiredWorkers {
    recheck: Option<Recheck>,
    watcher: Option<tokio::task::JoinHandle<()>>,
}
impl RetiredWorkers {
    fn finished(&mut self) -> bool {
        if self.recheck.as_ref().is_some_and(|r| !r.job.is_finished())
            || self.watcher.as_ref().is_some_and(|h| !h.is_finished()) { return false; }
        if let Some(r) = self.recheck.take() { let _ = r.job.join(); }
        true
    }
}

struct Quarantine<T>(std::sync::Mutex<Option<T>>);
impl<T> Quarantine<T> {
    const fn new() -> Self { Self(std::sync::Mutex::new(None)) }
    fn busy(&self, finished: impl FnOnce(&mut T) -> bool) -> bool {
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if q.as_mut().is_some_and(|old| !finished(old)) { return true; }
        q.take();
        false
    }
    fn retire(&self, workers: T) {
        // The channel has just one owner; admission first reaps its predecessor.
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(q.is_none());
        *q = Some(workers);
    }
}
static RETIRED: Quarantine<RetiredWorkers> = Quarantine::new();

fn admit_visit(q: &Quarantine<RetiredWorkers>) -> Result<(), &'static str> {
    if q.busy(RetiredWorkers::finished) || video::LocalPlayback::channel_busy() { Err(t!("Stopping playback…")) } else { Ok(()) }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.lease.cancel();
        self.wake.stop_watch();
        RETIRED.retire(RetiredWorkers { recheck: self.recheck.take(),
            watcher: self.wake.watcher.take() });
    }
}

impl Session {
    pub(super) fn open(
        g: &Gallery, app: &SteamApp, ctx: &egui::Context, source: PathBuf, origin: Id, view_epoch: u64,
    ) -> Result<Self, &'static str> {
        admit_visit(&RETIRED)?;
        Self::open_inner(g, app, ctx, source, origin, view_epoch, None).ok_or_else(disabled_reason)
    }

    pub(super) fn open_selection(
        g: &Gallery, app: &SteamApp, ctx: &egui::Context, key: TrimReviewKey,
        origin: Id, view_epoch: u64,
    ) -> Result<Self, &'static str> {
        admit_visit(&RETIRED)?;
        let draft_instance = g.trim.as_ref().ok_or_else(disabled_reason)?.draft_instance;
        let selection = SelectionPreview { key, launch_epoch: app.state.launch_epoch, draft_instance };
        Self::open_inner(g, app, ctx, selection.key.source.clone(), origin, view_epoch, Some(selection)).ok_or_else(disabled_reason)
    }

    fn open_inner(
        g: &Gallery, app: &SteamApp, ctx: &egui::Context, source: PathBuf, origin: Id, view_epoch: u64,
        selection: Option<SelectionPreview>,
    ) -> Option<Self> {
        let scope = g.scope.clone()?;
        let mut wake = PlaybackWake::capture(ctx)?;
        let range = selection.as_ref().map(|p| p.key.range);
        let ready = match &selection {
            None => g.selection_ready(true),
            Some(preview) => g.pending.is_none() && g.pending_playback.is_none()
                && g.local_player.is_none() && g.confirm.is_none() && !g.shared
                && !g.filter_dropdown_open && g.steam_overlay.is_none()
                && preview.selected(g, app, scope.1, view_epoch),
        };
        if ctx.viewport_id() != egui::ViewportId::ROOT || app.exiting || app.login.cancelling
            || app.login.signing_in.is_some() || !g.same_scope(app, scope.1)
            || !ready || !can_offer_mode(g.album.as_ref(), g.shared, range)
        {
            return None;
        }
        let a = g.album.as_ref()?;
        let stamp = a.inspected?;
        let identity_expected = a.selected_id?;
        let (root_fd, root) = a.entry_dir(a.at)?;
        if a.current_local_path().as_deref() != Some(source.as_path()) || source.parent() != Some(root)
            || recording::default_recordings_dir().as_deref() != Some(root)
        {
            return None;
        }
        let asset = recording::owned_recording_assets(root, scope.0).remove(&source)?;
        if !receipt_matches(&asset, scope.0, scope.1, &source)
            || selection.as_ref().is_some_and(|p|
                checked_trim_range_ms(p.key.range.start_ms, p.key.range.end_ms, p.key.total) != Some(p.key.range)
                || p.key.range.end_ms > asset.duration_ms
                || asset.publication_stamp() != p.key.stamp)
        {
            return None;
        }
        let name = a.names.get(a.at)?;
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(fd(root_fd).join(name)).ok()?;
        let m = file.metadata().ok()?;
        if entry_stamp(name, &m) != Some(stamp) || identity(&m) != Some(identity_expected)
            || !preview_size_allowed(asset.container, m.len(), range) {
            return None;
        }

        let source_reader = file.try_clone().ok()?;
        let managed = managed_preview(asset.container, m.len(), range);
        let publication = Arc::new(Publication::pin(root, root_fd, file, asset, range)?);
        let cancelled = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&publication);
        let abort = Arc::clone(&cancelled);
        let (tx, receipt) = std::sync::mpsc::sync_channel(1);
        let deadline = Instant::now() + INITIAL_CHECK_LIMIT;
        let ticket = next_media_d01_instance();
        let uid = recording_trim_uid();
        let owner = scope.0;
        let len = m.len();
        let token = if managed {
            let verify = move |reader: &mut dyn std::io::Read| {
                let live = || !abort.load(Ordering::Acquire) && Instant::now() < deadline
                    && recording_trim_uid() == uid && observed.asset.scope.account == owner;
                if !live() || observed.current_version().is_none()
                    || !verify_stream_digest(reader, len, &observed.asset.sha256, &live) {
                    return false;
                }
                // Same original authoritative publication proof, no relaxed
                // index, actor, file, timeout or cancellation policy.
                observed.verify(deadline, &abort).is_some_and(|version| live()
                    && observed.current_version() == Some(version) && tx.send(version).is_ok())
            };
            if range.is_some() {
                video::LocalFile::new_managed_recording(source_reader, len, ticket, verify).ok()?
            } else {
                video::LocalFile::new_managed_full_recording(source_reader, len, ticket, verify).ok()?
            }
        } else {
            // Small ordinary playback and small MP4 selected playback retain
            // the original bounded byte-image decoder and digest contract.
            video::LocalFile::new(source_reader, len, ticket, move |bytes| {
                use sha2::{Digest, Sha256};
                if abort.load(Ordering::Acquire) || Instant::now() >= deadline
                    || format!("{:x}", Sha256::digest(bytes)) != observed.asset.sha256
                {
                    return false;
                }
                observed.verify(deadline, &abort).is_some_and(|version| tx.send(version).is_ok())
            }).ok()?
        };
        // The same verified pinned token now also carries the immutable
        // half-open PCM boundary. This binds bounds, not sound permission.
        let token = if let Some(preview) = &selection {
            token.with_selection_bounds_ms(preview.key.range.start_ms, preview.key.range.end_ms).ok()?
        } else { token };
        // Set silence before workers exist. The selected first frame remains
        // paused so even a one-second range offers a fresh explicit sound
        // choice; ordinary playback still starts on its first verified frame.
        let opts = if selection.is_some() {
            video::Options { muted: true, volume: 0.0, ..Default::default() }
        } else { video::Options::default() };
        if !wake.current(ctx) { return None; }
        let (mut player, lease) = video::Player::new_local(ctx, token, opts).ok()?;
        if !wake.current(ctx) {
            cancelled.store(true, Ordering::Release);
            lease.cancel();
            return None;
        }
        wake.watch(app, &lease, &cancelled, ctx);
        if let Some(preview) = &selection {
            player.seek(preview.key.range.start_ms as f64/1000.0);
        }
        let origin_is_tile = selection.is_none() && super::is_steam_skin(ctx)
            && origin == a.tile_focus_id(a.at);
        Some(Self {
            player, lease, origin, origin_is_tile, scope, view_epoch, wake, uid,
            login: Login::capture(&app.state), stamp, identity: identity_expected,
            publication, cancelled, initial: Some(InitialCheck { deadline, receipt }), verified: None,
            recheck: None, reproof: None, last_submitted_epoch: None, held_eof: false,
            positioned_after_eof: false, play_on_frame: selection.is_none(),
            resume_anchor: selection.as_ref().map_or(0.0,|p| p.key.range.start_ms as f64/1000.0),
            proved_tail: None,
            selection_played: false,
            selection_sound: SelectionSoundNotice::default(),
            closing: None, notice: None,
            seek_draft: None, volume_draft: None,
            seek_pointer: Default::default(), volume_pointer: Default::default(),
            rail_focus: Default::default(), transport_focus: Default::default(),
            back_pointer: Default::default(), button_gestures: Default::default(),
            preferred: true, selection,
        })
    }

    // Navigation back to a still-current authenticated visit is distinct
    // from permission to decode/play the old asset. It grants no media access.
    fn return_visit_current(&self,g:&Gallery,app:&SteamApp,page_epoch:u64,ctx:&egui::Context)->bool{
        ctx.viewport_id()==egui::ViewportId::ROOT && !app.exiting && !app.login.cancelling
            && app.login.signing_in.is_none() && !g.shared && page_epoch==self.view_epoch
            && self.uid==recording_trim_uid() && self.login.matches(&app.state)
            && g.scope.as_ref()==Some(&self.scope) && g.same_scope(app,self.scope.1)
    }

    fn selected(&self, g: &Gallery, app: &SteamApp, page_epoch: u64, ctx: &egui::Context) -> bool {
        if !self.return_visit_current(g,app,page_epoch,ctx)
            || self.selection.as_ref().is_some_and(|p| !p.selected(g,app,self.scope.1,page_epoch)){
            return false;
        }
        let Some(a) = &g.album else { return false };
        a.inspected == Some(self.stamp) && a.selected_id == Some(self.identity)
            && a.current_kind() == Some(MediaKind::Clip)
            && a.sources.get(a.at) == Some(&EntrySource::Recordings)
            && a.current_local_path().as_ref() == Some(&self.publication.asset.path)
            && a.entry_dir(a.at).is_some_and(|(dir, root)| {
                root == self.publication.root.as_path() && dir.metadata().is_ok_and(|m| {
                    m.is_dir() && self.publication.ancestors.first().is_some_and(|(_, id)| *id == Identity::of(&m))
                })
            })
    }

    fn retire_picture_intents(&mut self) {
        self.seek_draft = None;
        self.volume_draft = None;
        self.seek_pointer = Default::default();
        self.volume_pointer = Default::default();
        self.button_gestures = Default::default();
        // Focus recovery and the separately scoped Back gesture deliberately
        // survive an expected picture wait. They preserve no media action.
    }

    fn retire_publication(&mut self) -> Result<(), PlaybackNotice> {
        let previous = self.reproof;
        let phase = previous.map_or_else(|| ProofTransport::capture(
            self.player.is_paused(), self.player.status() == video::Status::Ended,
            self.play_on_frame, self.held_eof, self.positioned_after_eof,
        ), |old| old.transport);
        let anchor = previous.map_or(self.resume_anchor, |old| old.anchor);
        let mut retirement = ProofRetirement::new(phase, anchor, self.last_submitted_epoch)
            .ok_or(PlaybackNotice::SourceChanged)?;
        retirement.retain_epoch(previous.and_then(|old| old.retired_epoch));
        retirement.retain_epoch(self.player.local_decoded_frame().map(|frame| frame.decode_epoch));
        if let Some(preview) = &self.selection {
            if !preview.bounds_ok(anchor) {
                return Err(PlaybackNotice::SourceChanged);
            }
            // Retain only the already-proved legal EOF obligation. This is
            // not permission to display the old endpoint or borrow sound.
            if previous.is_none() && phase == ProofTransport::Ended && !self.held_eof
                && selection_step(preview.key.range, self.lease.ticket(), self.player.position(), true,
                    self.player.local_decoded_frame().map(|f| (f.ticket, f.pts_seconds)),
                    self.verified.is_some(), self.selection_played) != SelectionStep::HoldEnd
            {
                return Err(PlaybackNotice::SourceChanged);
            }
        }

        // Stop audio immediately, even if the player says Paused or Ended:
        // ordinary pause can retain buffered PCM, and a selection's grant
        // cannot be carried into a fresh verification epoch.
        self.verified = None;
        self.play_on_frame = false;
        self.selection_sound.clear();
        self.player.pause();
        if self.selection.is_some() {
            self.player.set_muted(true);
            self.player.set_volume(0.0);
        }
        self.proved_tail = None;
        self.retire_picture_intents();
        self.reproof = Some(retirement);
        self.prepare_reproof_seek()
    }

    fn prepare_reproof_seek(&mut self) -> Result<(), PlaybackNotice> {
        let Some(mut retirement) = self.reproof else { return Ok(()); };
        if self.player.status() == video::Status::Failed || self.player.error().is_some() {
            // Player::seek does not clear a terminal decoder error. Do not
            // relabel a retired error as failure of a newly authorized file.
            return Err(PlaybackNotice::CheckUnavailable);
        }
        if retirement.seek_issued { return Ok(()); }
        // Native local_seek_target accepts the normal initial zero target
        // before duration readback. Once a real picture was submitted, do
        // not silently restore an anchor outside the known immutable source.
        let duration = self.player.duration();
        if self.selection.is_none() && (
            (!duration.is_finite() || duration <= 0.0)
                && (retirement.retired_epoch.is_some() || retirement.anchor != 0.0)
            || duration.is_finite() && duration > 0.0 && retirement.anchor > duration
        ) {
            return Err(PlaybackNotice::CheckUnavailable);
        }
        retirement.retain_epoch(self.player.local_decoded_frame().map(|frame| frame.decode_epoch));
        self.player.seek(retirement.anchor);
        // A successful seek invalidates the old uploaded picture immediately.
        // Only Player::poll can publish a successor frame.
        if self.player.local_decoded_frame().is_some() {
            return Err(PlaybackNotice::CheckUnavailable);
        }
        retirement.seek_issued = true;
        self.reproof = Some(retirement);
        Ok(())
    }

    fn proof_ready(&self) -> Authorization {
        if self.reproof.is_some_and(|r| !r.seek_issued) { Authorization::Pending }
        else { Authorization::Ready }
    }

    fn authorized_frame(&self) -> Option<video::LocalDecodedFrame> {
        self.verified?;
        let frame = self.player.local_decoded_frame()?;
        self.reproof.is_none_or(|r| r.accepts(self.lease.ticket(), &frame)).then_some(frame)
    }

    fn picture_current(&mut self, ctx: &egui::Context, proof: FrameProof) -> bool {
        if self.closing.is_some() { return false; }
        match self.check_publication(ctx, Instant::now()) {
            Authorization::Ready => self.authorized_frame().zip(self.verified)
                .is_some_and(|(frame, version)| FrameProof::from_frame(&frame, version) == proof),
            Authorization::Pending => false,
            Authorization::Revoked(reason) => { self.stop(Some(reason)); false }
        }
    }

    fn check_publication(&mut self, ctx: &egui::Context, now: Instant) -> Authorization {
        use std::sync::mpsc::TryRecvError;
        use Authorization::{Pending, Revoked};
        use PlaybackNotice::{CheckUnavailable, SourceChanged};

        // A wake is a quiet lifetime retirement, not a changed-file error.
        // Keep the original return visit/focus, but never authorize an old
        // receipt, picture, seek or PCM session after a monitor transition.
        if !self.wake.current(ctx) {
            self.close();
            return Revoked(SourceChanged);
        }
        // Explicit Back/cancel is final for this ticket, even if a prior
        // picture was submitted earlier in this pass.
        if self.closing.is_some() || self.cancelled.load(Ordering::Acquire) {
            return Revoked(SourceChanged);
        }
        let Some(current) = self.publication.current_version() else {
            return Revoked(SourceChanged);
        };
        if let Some(initial) = &self.initial {
            if let Err(reason) = proof_before_deadline(now, initial.deadline) {
                return Revoked(reason);
            }
            match initial.receipt.try_recv() {
                Ok(version) => { self.initial = None; self.verified = Some(version); }
                Err(TryRecvError::Empty) => return Pending,
                Err(TryRecvError::Disconnected) => return Revoked(SourceChanged),
            }
        }
        if let Err(reason) = self.prepare_reproof_seek() { return Revoked(reason); }
        let deadline = if let Some(active) = &self.recheck {
            if let Err(reason) = proof_before_deadline(now, active.deadline) {
                return Revoked(reason);
            }
            if !active.job.is_finished() {
                return Pending;
            }
            let active = self.recheck.take().expect("finished recheck");
            let version = match active.job.join() {
                Ok(Some(version)) => version,
                Ok(None) => return Revoked(SourceChanged),
                Err(_) => return Revoked(CheckUnavailable),
            };
            if self.publication.current_version() == Some(version) {
                self.verified = Some(version);
                return self.proof_ready();
            }
            // The evidence raced another index version before the UI consumed
            // it. Keep audio/frame gated; reuse the deadline, never the proof.
            active.deadline
        } else {
            if self.verified == Some(current) {
                return self.proof_ready();
            }
            if let Err(reason) = self.retire_publication() { return Revoked(reason); }
            now + RECHECK_LIMIT
        };
        if let Err(reason) = proof_before_deadline(Instant::now(), deadline) {
            return Revoked(reason);
        }
        self.recheck = Recheck::start(Arc::clone(&self.publication), Arc::clone(&self.cancelled), self.lease.clone(), deadline, ctx);
        if self.recheck.is_some() { Pending } else { Revoked(CheckUnavailable) }
    }

    fn stop(&mut self, notice: Option<PlaybackNotice>) {
        self.verified = None;
        self.reproof = None;
        self.play_on_frame = false;
        self.selection_sound.clear();
        self.held_eof = false;
        self.positioned_after_eof = false;
        self.proved_tail = None;
        self.seek_draft = None;
        self.volume_draft = None;
        self.seek_pointer = Default::default();
        self.volume_pointer = Default::default();
        self.rail_focus = Default::default();
        self.transport_focus = Default::default();
        self.back_pointer = Default::default();
        self.button_gestures = Default::default();
        self.cancelled.store(true, Ordering::Release);
        self.lease.cancel();
        self.wake.stop_watch();
        if self.closing.is_none() {
            self.closing = Some(Instant::now());
            self.notice = notice;
        }
    }

    pub(super) fn close(&mut self) {
        // Explicit Back takes precedence over a pending error, including the
        // interval while we wait for the revoked session's workers to join.
        self.notice = None;
        self.stop(None);
    }

    fn exit_after_controls(&mut self, action: Option<PlaybackAction>, failure: Option<PlaybackNotice>) -> bool {
        match player_exit(action, failure) {
            Some(PlayerExit::Back) => self.close(),
            Some(PlayerExit::DecoderFailure(notice)) => self.stop(Some(notice)),
            None => return false,
        }
        true
    }

    fn button_intent(&self, slot: usize) -> Option<ButtonIntent> {
        match slot {
            0 => Some(ButtonIntent::transport(
                self.player.is_paused(), self.player.status() == video::Status::Ended || self.held_eof,
            )),
            1 => Some(ButtonIntent::SkipBack),
            2 => Some(ButtonIntent::SkipForward),
            5 if self.player.has_audio() => Some(ButtonIntent::Mute { was_muted: self.player.muted() }),
            _ => None,
        }
    }

    fn playback_action(&mut self, action: PlaybackAction, timeline: Option<RailRange>) {
        // Selection actions are handled by their own visible checked controls.
        // Ordinary seek, replay-from-zero or mixer commands cannot escape it.
        if self.selection.is_some() {
            if matches!(action, PlaybackAction::Back) { self.close(); }
            return;
        }
        match action {
            PlaybackAction::Button(intent) if self.button_intent(intent.slot()) == Some(intent) => {
                match intent {
                    ButtonIntent::Play => self.player.play(),
                    ButtonIntent::Replay => {
                        // A re-proved EOF is paused on a new epoch's picture,
                        // not the native terminal status. Explicit Replay
                        // always restarts at zero, waits for a fresh picture,
                        // and only then makes the requested sound eligible.
                        self.player.pause();
                        self.held_eof = false;
                        self.positioned_after_eof = false;
                        self.resume_anchor = 0.0;
                        self.player.seek(self.resume_anchor);
                        if self.player.local_decoded_frame().is_some() {
                            self.stop(Some(PlaybackNotice::CheckUnavailable));
                        } else {
                            self.play_on_frame = true;
                        }
                    }
                    ButtonIntent::Pause => {
                        if let Some(timeline) = timeline {
                            // Freeze the submitted picture, not the interpolated
                            // audio clock. A seek still retires old buffered PCM.
                            self.player.pause();
                            self.play_on_frame = false;
                            self.resume_anchor = timeline.position;
                            self.player.seek(self.resume_anchor);
                        }
                    }
                    ButtonIntent::SkipBack | ButtonIntent::SkipForward => {
                        if let Some(timeline) = timeline {
                            let delta = if intent == ButtonIntent::SkipBack { -5.0 } else { 5.0 };
                            self.position_ordinary(timeline, timeline.shifted(timeline.position, delta));
                        }
                    }
                    ButtonIntent::Mute { was_muted } => self.player.set_muted(!was_muted),
                    ButtonIntent::SelectionMuted | ButtonIntent::SelectionSound => {},
                }
            }
            PlaybackAction::Seek(position) => {
                if let Some(timeline) = timeline {
                    self.position_ordinary(timeline, position);
                }
            }
            PlaybackAction::Volume(volume) if self.player.has_audio() => {
                self.player.set_volume(volume);
            }
            PlaybackAction::Back => self.close(),
            _ => {}
        }
    }

    fn position_ordinary(&mut self, timeline: RailRange, requested: f64) {
        let status = if self.held_eof { video::Status::Ended } else { self.player.status() };
        let Some(seek) = timeline.seek_request(requested, status) else { return; };
        if seek.pause_before_seek {
            self.player.pause();
            self.play_on_frame = false;
            self.positioned_after_eof = true;
        }
        self.held_eof = false;
        self.resume_anchor = seek.position;
        self.player.seek(self.resume_anchor);
        if self.player.local_decoded_frame().is_some() {
            self.stop(Some(PlaybackNotice::CheckUnavailable));
        }
    }

    fn selection_position(&mut self, relative: f64, resume_muted: bool) -> bool {
        let Some(target) = self.selection.as_ref()
            .and_then(|p| selection_seek_target(p.key.range, relative))
        else { return false; };
        // Every ordinary positioning action retires the previous PCM grant.
        // Resume only after a newly authorized picture has really been painted.
        self.player.pause();
        self.player.set_muted(true);
        self.player.set_volume(0.0);
        self.positioned_after_eof = self.held_eof || self.player.status() == video::Status::Ended;
        self.held_eof = false;
        self.resume_anchor = target;
        self.play_on_frame = resume_muted;
        self.selection_played = resume_muted;
        self.selection_sound.clear();
        self.player.seek(target);
        if self.player.local_decoded_frame().is_some() {
            self.stop(Some(PlaybackNotice::CheckUnavailable));
        }
        true
    }

    fn control(&self, slot: usize) -> Id {
        Id::new(("managed-clip", self.lease.ticket(), slot))
    }

    fn live_transport_proof(&self) -> Option<FrameProof> {
        Some(FrameProof { ticket: self.lease.ticket(),
            decode_epoch: self.player.local_decode_epoch()?, verified: self.verified? })
    }

    fn remember_transport_focus(
        &mut self, action: PlaybackAction, shown: Option<FrameProof>, focused: Option<Id>,
    ) {
        let Some(slot) = transport_successor_slot(action, self.selection.is_some()) else { return; };
        let id = self.control(slot);
        if self.closing.is_none() && focused == Some(id) && let Some(shown) = shown {
            self.transport_focus.arm(id, shown, self.player.local_decode_epoch());
        }
    }
}

fn visible_rail_geometry(ui: &Ui, rail: Rect, axis: Rect, clip: Rect, scale: f32) -> Option<TimelineGeometry> {
    if !media_d01_visible(ui, rail, clip) || ui.ctx().will_discard() { return None; }
    TimelineGeometry::new(rail, axis, ui.ctx().pixels_per_point(), scale)
}

fn player_fresh_controller(ui: &Ui, root_fresh: bool) -> bool {
    root_fresh && !ui.input(|i| i.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: egui::Key::Enter | egui::Key::Space,
            pressed: true, repeat: true, .. })))
}

fn edit_rail(
    draft: &mut Option<RailDraft>,
    pointer: &mut TimelinePointer<RailView>,
    focus: &mut crate::bigpicture::focus::Focus,
    ui: &Ui,
    id: Id,
    rail: Rect,
    axis: Rect,
    clip: Rect,
    scale: f32,
    proof: Option<FrameProof>,
    timeline: Option<RailRange>,
    seek_window: Option<SeekWindow>,
    fresh_controller: bool,
) -> (bool, bool, Option<f64>) {
    let current = proof.zip(timeline).and_then(|(proof, timeline)| {
        let geometry = visible_rail_geometry(ui, rail, axis, clip, scale)?;
        Some((RailView { proof, geometry, duration_bits: timeline.duration.to_bits(), seek_window }, timeline))
    });
    // The focus owner handles keyboard/controller activation. The separate
    // widget owns only the current pointer gesture.
    let response = current.map(|(view, _)| ui.interact(
        rail, id.with(("pointer", view.proof.decode_epoch)), egui::Sense::click_and_drag(),
    ));
    let sample = TimelinePointerSample::read(ui, rail, clip, response.as_ref());
    let pressed = sample.pressed;
    let down = sample.down;
    let released = ui.input(|input| input.pointer.primary_released()
        || input.raw.events.iter().any(|event| matches!(event,
            egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: false, .. })));
    let current = current.filter(|_| sample.live);
    let pointer = pointer.observe(ui.ctx().cumulative_frame_nr(), current.map(|(view, _)| view), sample);
    let Some((view, timeline)) = current else {
        *draft = None;
        return (false, pointer.blocking, None);
    };
    let continuous = pointer.continuous;
    *draft = if continuous { draft.and_then(|draft| draft.current(Some(view))) } else { None };

    let mut target = None;
    if pointer.blocking {
        if pointer.started { restore_focus(focus, id); }
        *draft = pointer.preview_x.and_then(|x| timeline.pointer_target(axis, x))
            .map(|target| RailDraft { view, input: RailInput::Pointer, target });
        target = pointer.committed_x.and_then(|x| timeline.pointer_target(axis, x));
    } else {
        if draft.is_some_and(|draft| draft.input == RailInput::Pointer) { *draft = None; }
        let from_rail = focus.direction_source_id() == Some(id);
        if let Some(draft) = draft.as_mut()
            && from_rail
            && let Some(dir @ (Dir::Left | Dir::Right)) = focus.last_dir
        {
            let step = timeline.edit_step(view.seek_window.is_some());
            draft.target = timeline.shifted(draft.target, if dir == Dir::Left { -step } else { step });
            focus.redirect_direction(id);
        }
        if focus.current != Some(id) {
            *draft = None;
        }
        if !fresh_controller && focus.controller_press_on(id) { focus.take_press(); }
        if continuous && fresh_controller && !pressed && !down && !released && focus.controller_press_on(id) && !focus.moved {
            focus.take_press();
            if let Some(draft) = draft.take() {
                target = Some(draft.target);
            } else {
                *draft = Some(RailDraft { view, input: RailInput::Keys, target: timeline.position });
            }
        }
    }
    // Rect::NOTHING prevents a second egui click widget over the same rail.
    let hit = focus.item(ui, id, rail, Rect::NOTHING, Place::Page);
    (hit.focused, pointer.blocking, target)
}

fn player_back_action(
    pointer: &mut TimelinePointer<BackView>, ui: &Ui, rect: Rect, clip: Rect,
    scale: f32, ticket: u64, selection: bool, eligible: bool,
    controller: bool, response: Option<&egui::Response>,
) -> bool {
    let sample = TimelinePointerSample::read(ui, rect, clip, response);
    let view = (eligible && sample.live && ticket != 0 && !ui.ctx().will_discard())
        .then(|| TimelineGeometry::new(rect, rect, ui.ctx().pixels_per_point(), scale))
        .flatten().map(|geometry| BackView { ticket, selection, geometry });
    let observed = pointer.observe(ui.ctx().cumulative_frame_nr(), view, sample);
    // Unlike scrubbing, Back is a button, not an endpoint-clamping drag.
    let click = response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary))
        && ui.input(|i| i.raw.events.iter().any(|e| matches!(e,
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. }
            if rect.contains(*pos) && clip.contains(*pos))));
    (view.is_some() && observed.committed_x.is_some() && click)
        || (controller && view.is_some() && !observed.blocking)
}

fn rail_art(rail: Rect) -> Rect {
    Rect::from_min_max(pos2(rail.left(), rail.top() + rail.height() * 0.44), rail.max)
}

fn rail_label_rect(rail: Rect) -> Rect {
    Rect::from_min_max(rail.min, pos2(rail.right(), rail.top() + rail.height() * 0.44))
}

fn rail_label_font(rect: Rect, scale: f32) -> egui::FontId {
    w::font((14.0 * scale).min(rect.height()))
}

fn rail_label_fits(p: &egui::Painter, rail: Rect, scale: f32, text: &str) -> bool {
    let rect = rail_label_rect(rail);
    let visible = rect.intersect(p.clip_rect());
    visible.is_positive() && visible.left() == rect.left()
        && paint::text_width(p, text, rail_label_font(rect, scale)) <= visible.width()
}

// A disabled audio reason may occupy spare text space without moving
// either slider, its focus rectangle, or a pending seek draft's label.
fn unavailable_rail_labels(p: &egui::Painter, seek: Rect, volume: Rect, scale: f32,
    reason: &str, timeline: Option<RailRange>, seek_editing: bool) -> (Rect, Rect)
{
    if seek_editing || rail_label_fits(p, volume, scale, reason) {
        return (seek, volume);
    }
    let right = volume.right().min(p.clip_rect().right());
    let needed = paint::text_width(p, reason, rail_label_font(rail_label_rect(volume), scale));
    let left = right - needed - 1.0; // keep the final glyph inside the clip
    let end = seek.right().min(left - 8.0 * scale);
    let seek_label = Rect::from_min_max(seek.min, pos2(end, seek.bottom()));
    let volume_label = Rect::from_min_max(pos2(left, volume.top()), pos2(right, volume.bottom()));
    if seek_label.is_positive()
        && rail_label_fits(p, volume_label, scale, reason)
        && match timeline {
            Some(timeline) => !ordinary_time_label(timeline, None,
                |text| rail_label_fits(p, seek_label, scale, text)).is_empty(),
            None => rail_label_fits(p, seek_label, scale, "–:– / –:–"),
        }
    {
        (seek_label, volume_label)
    } else {
        (seek, volume)
    }
}

fn rail_value_label(label: &str, separator: &str, value: &str, fits: impl Fn(&str) -> bool) -> String {
    let full = format!("{label}{separator}{value}");
    if fits(&full) { full }
    else if fits(value) { value.into() }
    // Never present a clipped percentage or a partial unavailable reason.
    else { String::new() }
}

fn ordinary_volume_label(label: &str, position: f64, draft: Option<RailDraft>,
    fits: impl Fn(&str) -> bool) -> String
{
    let value = format!("{}%", (position * 100.0).round() as u32);
    if let Some(draft) = draft {
        let shown = format!("{label} {value}");
        let target = format!("{}%", (draft.target * 100.0).round() as u32);
        rail_draft_label(&shown, target, draft.input, fits)
    } else {
        rail_value_label(label, " ", &value, fits)
    }
}

fn ordinary_time_label(timeline: RailRange, draft: Option<RailDraft>,
    fits: impl Fn(&str) -> bool) -> String
{
    let current = playback_readback_ms(timeline.position, timeline.duration);
    let end = playback_readback_ms(timeline.duration, timeline.duration);
    let shown = format!("{current} / {end}");
    if let Some(draft) = draft {
        // The endpoint can be drawn as a duration, not picked as a frame.
        // Use the same interior projection as the eventual seek command.
        return rail_draft_label(&shown,
            playback_readback_ms(timeline.seek_position(draft.target), timeline.duration),
            draft.input, fits);
    }
    if fits(&shown) { return shown; }

    // These strings already use the same corrected milliseconds as the
    // actual PTS readback. Drop display precision only, never seek precision.
    // A subsecond clip must not become a misleading 00:00 / 00:00.
    let compact_current = if timeline.duration >= 1.0 {
        let current_whole = current.split('.').next().unwrap_or(&current);
        let end_whole = end.split('.').next().unwrap_or(&end);
        let compact = format!("{current_whole} / {end_whole}");
        if fits(&compact) { return compact; }
        current_whole
    } else {
        &current
    };
    if fits(&current) { current }
    else if fits(compact_current) { compact_current.into() }
    else { String::new() }
}

// The selection header reports the exact immutable trim interval, not the
// decoder's possibly shorter video tail. Keep the interval length visible
// even when the mode or both absolute endpoints no longer fit.
fn selection_header_label(mode: &str, range: ClipTrimRangeMs,
    fits: impl Fn(&str) -> bool) -> String
{
    let duration = format_trim_ms(range.duration_ms());
    let bounds = format!("{} – {} ({duration})",
        format_trim_ms(range.start_ms), format_trim_ms(range.end_ms));
    let full = format!("{mode} · {bounds}");
    let compact = format!("{mode} · {duration}");
    if fits(&full) { full }
    else if fits(&bounds) { bounds }
    else if fits(&compact) { compact }
    else { duration }
}

// A selection's rail is actual submitted video time, which may end before
// the millisecond-aligned selected/export interval. Keep the exact ms readback
// for millisecond boundaries and preserve real microseconds when necessary.
// The separate header still reports the immutable interval.
fn selection_readback_time(seconds: f64, duration: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 || !duration.is_finite() || duration <= 0.0 {
        return playback_readback_ms(seconds, duration);
    }
    let us = (seconds.min(duration) * 1e6).round() as u64;
    let duration_us = (duration * 1e6).round() as u64;
    let ms = format_trim_ms(us / 1000);
    if us % 1000 != 0 || duration_us % 1000 != 0 {
        format!("{ms}{:03}", us % 1000)
    } else {
        ms
    }
}

// Never round an actual selection cursor to whole seconds merely to fit.
fn selection_time_label(timeline: RailRange, draft: Option<RailDraft>,
    fits: impl Fn(&str) -> bool) -> String
{
    let exact = |seconds: f64| selection_readback_time(seconds, timeline.duration);
    let current = exact(timeline.position);
    let end = exact(timeline.duration);
    let shown = format!("{current} / {end}");
    if let Some(draft) = draft {
        return rail_draft_label(&shown, exact(timeline.seek_position(draft.target)), draft.input, fits);
    }
    if fits(&shown) { shown }
    else if fits(&current) { current }
    else { String::new() }
}

fn rail_draft_label(shown: &str, target: String, input: RailInput, fits: impl Fn(&str) -> bool) -> String {
    let keys = if input == RailInput::Keys { "  ← → · A" } else { "" };
    let full = format!("{shown}  →  {target}{keys}");
    if fits(&full) { return full; }
    // The pending value, not the earlier readback, must survive the narrow
    // rail's one-row ellipsis. Keep the keyboard hint when it still fits.
    let compact = format!("→ {target}{keys}");
    if fits(&compact) { return compact; }
    let value = format!("→ {target}");
    if fits(&value) { value } else { target }
}

fn draw_rail(
    p: &egui::Painter,
    rail: Rect,
    label_rail: Rect,
    scale: f32,
    label: &str,
    range: Option<RailRange>,
    draft: Option<RailDraft>,
    focused: bool,
    color: Color32,
) {
    if !rail.is_positive() { return; }
    let label_rect = rail_label_rect(label_rail);
    if !label.is_empty() {
        let label_p = p.with_clip_rect(label_rect.intersect(p.clip_rect()));
        paint::line(&label_p, pos2(label_rect.left(), label_rect.center().y), Align2::LEFT_CENTER,
            label, rail_label_font(label_rect, scale), color, label_rect.width());
    }
    let art = rail_art(rail);
    if let Some(range) = range {
        let target = draft.map_or(range.position, |d| d.target);
        let fraction = (target / range.duration).clamp(0.0, 1.0) as f32;
        paint_sp_slider_track(p, art, fraction, None, focused, false, scale);
    } else {
        let axis = compute_sp_slider_geometry(art, 0.0, scale).track;
        if axis.is_positive() {
            p.rect_filled(axis, paint::radius(3.0 * scale), color.gamma_multiply(0.45));
        }
    }
}

fn draw_seek_rail(
    p: &egui::Painter,
    rail: Rect,
    label_rail: Rect,
    scale: f32,
    label: &str,
    range: Option<RailRange>,
    draft: Option<RailDraft>,
    focused: bool,
    color: Color32,
) {
    // A draft is a requested position, not a decoder receipt. Keep the
    // filled rail and solid thumb on the actually submitted picture.
    draw_rail(p, rail, label_rail, scale, label, range, None, focused, color);
    if let Some((range, draft)) = range.zip(draft) {
        let art = rail_art(rail);
        let fraction = (range.seek_position(draft.target) / range.duration) as f32;
        let target = compute_sp_slider_geometry(art, fraction, scale);
        let readback = compute_sp_slider_geometry(art, (range.position / range.duration) as f32, scale);
        let radius = (4.0 * scale).min(target.handle_radius * 0.5);
        if radius > 0.0 && (target.handle_center.x - readback.handle_center.x).abs()
            > readback.handle_radius + radius
        {
            p.circle_stroke(target.handle_center, radius, egui::Stroke::new(scale, color));
        }
    }
}

// The viewport summary may lag a raw loss-of-focus event by one input
// pass. The earlier explicit retirement wins, even if focus returns in
// the same batch: no old decode/PCM or pointer draft can cross that loss.
fn playback_focus_live(raw_focused: bool, viewport_focused: Option<bool>,
    minimized: Option<bool>, focus_lost_event: bool) -> bool
{
    raw_focused && viewport_focused != Some(false) && minimized != Some(true) && !focus_lost_event
}

#[derive(Clone, Copy)]
struct PlayerLayout {
    area: Rect,
    stage: Rect,
    scale: f32,
    bar: f32,
    header: f32,
}

impl PlayerLayout {
    fn new(area: Rect, clip: Rect, scale: f32, selection: bool) -> Option<Self> {
        let area = visible_gallery_area(area, clip)?;
        if !scale.is_finite() || scale <= 0.0 { return None; }
        let scale = scale.max(0.1);
        let bar = (108.0 * scale).max(88.0).min(area.height() * 0.42);
        let header = if selection { (40.0 * scale).min(area.height() * 0.15) } else { 0.0 };
        let stage = Rect::from_min_max(pos2(area.left(), area.top() + header), pos2(area.right(), area.bottom() - bar));
        stage.is_positive().then_some(Self { area, stage, scale, bar, header })
    }

    fn ordinary_buttons_top(self) -> f32 { self.stage.bottom() + self.bar * 0.55 }

    fn button_rect(self, top: f32, count: usize, index: usize, inset: f32) -> Rect {
        if count == 0 || index >= count { return Rect::NOTHING; }
        let width = self.area.width() / count as f32;
        let left = self.area.left() + index as f32 * width;
        // End the final control at the exact visible edge rather than a
        // multiply/round that can push a focused Back one ulp out of clip.
        let right = if index + 1 == count { self.area.right() } else { left + width };
        Rect::from_min_max(pos2(left, top), pos2(right, self.area.bottom())).shrink(inset)
    }
}

fn prefer_ordinary_transport(
    focus: &mut crate::bigpicture::focus::Focus,
    transport: Id, back: Id, rails: [Id; 2], back_ready: bool,
) {
    // The first verified picture may suggest a new default, but an already
    // focused, actionable Back still owns its one-shot A/Enter. Its actual
    // activation and ticket remain checked by the normal Back control.
    if (back_ready && focus.controller_press_on(back))
        || focus.current.is_some_and(|id| rails.contains(&id))
    {
        return;
    }
    restore_focus(focus, transport);
}

fn playback_pointer(ui: &Ui, back_rect: Rect, clip: Rect) -> (bool, bool, bool) {
    ui.input(|input| {
        let busy = input.pointer.primary_pressed() || input.pointer.primary_down() || input.pointer.primary_released();
        let cancelled = input.raw.events.iter().any(|event| matches!(event,
            egui::Event::WindowFocused(false) | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. }));
        let pointing_back = busy && input.pointer.latest_pos().is_some_and(|pos|
            back_rect.contains(pos) && clip.contains(pos));
        (busy, input.raw.focused && !cancelled, pointing_back)
    })
}

fn transport_focus_abandoned(
    focus: &crate::bigpicture::focus::Focus, back: Id, pointing_back: bool, pointer_live: bool,
) -> bool {
    !pointer_live || pointing_back || focus.moved || focus.direction_source_id().is_some()
        || focus.current == Some(back) && focus.by_pointer
}

fn restore_player_origin(gallery: &mut Gallery, focus: &mut crate::bigpicture::focus::Focus, target: Id) {
    focus.take_press();
    gallery.pending_focus = Some(target);
    restore_focus(focus, target);
}

// The outer page still runs Focus::end on the return pass. Do not let an
// already drawn player button win that reconciliation over the gallery/trim
// opener restored below, or leave the retired controls on the old surface.
fn retire_player_surface(
    focus: &mut crate::bigpicture::focus::Focus,
    preferred: &mut Option<Id>,
    painter: &egui::Painter,
    area: Option<Rect>,
) {
    *preferred = None;
    focus.clear_page_geometry();
    if let Some(area) = area {
        painter.with_clip_rect(area.intersect(painter.clip_rect()))
            .rect_filled(area, 0.0, Color32::BLACK);
    }
}

// Navigate in the cancellation frame; never keep a dead video surface or
// transfer its notices into another visit. Its Drop quarantines workers.
fn leave_player(s: &mut Session, bp: &mut BigPicture, f: &mut Frame, ui: &Ui, area: Option<Rect>) {
    retire_player_surface(&mut bp.focus, &mut bp.preferred, ui.painter(), area);
    if s.return_visit_current(&bp.media,f.app,bp.page_focus_epoch,ui.ctx()){
        let source_current=s.selected(&bp.media,f.app,bp.page_focus_epoch,ui.ctx());
        if let Some(preview) = &s.selection {
            if source_current {
                // The exact original draft/range remains; never grant
                // endpoint review or sound on returning from preview.
                restore_player_origin(&mut bp.media, &mut bp.focus, s.origin);
            } else if preview.owns_current_draft(&bp.media) {
                // Revocation may retire this exact draft, never a
                // replacement draft or its newly edited range.
                bp.media.cancel_trim(&mut bp.focus);
            }
        } else {
            // B returns to the initiating control, not the mutable
            // selection. Only a tile's own exact anchor may rescan
            // for its previous position. Missing means neutral shelf focus.
            let anchor = s.origin_is_tile && super::is_steam_skin(ui.ctx())
                && bp.media.asset_return.as_ref().is_some_and(|anchor| {
                    matching_player_return(anchor, &s.scope, f.app.state.launch_epoch,
                        s.view_epoch, &s.publication.asset.path, s.stamp)
                });
            if anchor && bp.media.schedule_player_asset_return() {
                bp.focus.take_press();
                restore_focus(&mut bp.focus, shot_focus_id());
            } else if source_current {
                let target = if s.origin_is_tile {
                    bp.media.album.as_ref().map(|album| album.tile_focus_id(album.at))
                } else { Some(s.origin) };
                if let Some(target) = target {
                    restore_player_origin(&mut bp.media, &mut bp.focus, target);
                }
            }
        }
        if let Some(notice)=s.notice.take(){
            f.app.toast(f.now,t!("This video can't be played"),notice.description());
        }
    }
    ui.ctx().request_repaint();
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, area: Rect) -> bool {
    let Some(mut s) = bp.media.local_player.take() else { return false; };
    let visible_area = visible_gallery_area(area, ui.clip_rect());
    let layout = PlayerLayout::new(area, ui.clip_rect(), f.s, s.selection.is_some());
    let area = visible_area.unwrap_or(area);
    // Paintability is independent of authority: if a visible UI is disabled
    // or loses window focus we must still replace the previous image with black.
    let paintable = ui.is_visible() && visible_area.is_some();
    let visible = ui.is_enabled() && paintable && layout.is_some() && ui.ctx().input(|i| playback_focus_live(
        i.raw.focused, i.viewport().focused, i.viewport().minimized,
        i.raw.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false))),
    ));
    let valid = s.wake.current(ui.ctx()) && visible
        && s.selected(&bp.media, f.app, bp.page_focus_epoch, ui.ctx());
    if !valid || (s.closing.is_none()
        && (!s.wake.current(ui.ctx()) || !s.lease.renew_visible())) {
        s.close();
    }
    let mut authorized = false;
    let mut decoder_failure = None;
    if s.closing.is_none() {
        let verdict = s.check_publication(ui.ctx(), Instant::now());
        if let Authorization::Revoked(reason) = verdict {
            s.stop(Some(reason));
        } else {
            s.player.poll(ui.ctx());
            if !s.wake.current(ui.ctx()) || s.cancelled.load(Ordering::Acquire) {
                // The monitor can retire the native lease while poll returns
                // Failed. This is a quiet cancellation, never a decoder error.
                s.close();
            } else if s.player.status() == video::Status::Failed {
                // A frame/worker from the retired proof cannot become an
                // error receipt for its replacement. Leave the session closed.
                // A failed decoder authorizes no picture or transport. Keep
                // the independent Back receipt until the current controls can
                // resolve an explicit cancel, then close in this same pass.
                decoder_failure = Some(if s.reproof.is_some() { PlaybackNotice::CheckUnavailable }
                    else { PlaybackNotice::DecodeFailed });
            } else {
                // The decoder poll is outside the proof snapshot. Never
                // publish a picture without a fresh check after polling.
                if verdict == Authorization::Ready {
                    match s.check_publication(ui.ctx(), Instant::now()) {
                        Authorization::Ready => authorized = true,
                        Authorization::Pending => {}
                        Authorization::Revoked(reason) => s.stop(Some(reason)),
                    }
                }
            }
        }
    }
    // Check the actual decoded presentation coordinate, not a requested
    // seek target or playback clock. The native worker can clip a proved
    // source picture spanning the selection start; no outside picture may
    // be presented merely because that packet was a decode predecessor.
    let frame = authorized.then(|| s.authorized_frame()).flatten();
    if let Some(preview) = &s.selection && s.closing.is_none() && decoder_failure.is_none() {
        if !s.selected(&bp.media, f.app, bp.page_focus_epoch, ui.ctx()) {
            s.stop(Some(PlaybackNotice::SourceChanged));
        } else if s.reproof.is_none() && !s.held_eof {
            let range = preview.key.range;
            let clock = s.player.position();
            let ended = s.player.status() == video::Status::Ended;
            match selection_step(range,s.lease.ticket(),clock,ended,
                frame.as_ref().map(|f| (f.ticket,f.pts_seconds)),authorized,s.selection_played)
            {
                SelectionStep::HoldEnd => {
                    // Keep the authorized last picture and its actual PTS.
                    // Only a fresh Play or Sound activation can start again.
                    s.player.pause();
                    s.player.set_muted(true);
                    s.player.set_volume(0.0);
                    s.held_eof = true;
                    s.play_on_frame = false;
                    s.selection_sound.clear();
                    s.retire_picture_intents();
                }
                SelectionStep::Close => s.close(),
                SelectionStep::Continue => {}
            }
        }
        if s.closing.is_none() && !s.player.local_selection_audio_active() {
            // Revoked/failed/normal-seek epochs have no sound permit. Mirror
            // native silent fallback; don't infer authorization from a mixer.
            s.player.set_muted(true);
            s.player.set_volume(0.0);
        }
    }
    if s.closing.is_some() {
        leave_player(&mut s, bp, f, ui, paintable.then_some(area));
        return true;
    }

    // A valid session can reach here only with a positive visible layout.
    // Keep the same clip authority for both image and action rectangles.
    let Some(layout) = layout else {
        s.close();
        bp.media.local_player = Some(s);
        ui.ctx().request_repaint_after(SETTLE);
        return true;
    };
    let scale = layout.scale;
    let header = layout.header;
    let stage = layout.stage;
    let clip = ui.clip_rect().intersect(area);
    let painter = ui.painter().with_clip_rect(clip);
    painter.rect_filled(area, 0.0, Color32::BLACK);
    let mut proof = None;
    let mut presented_pts = None;
    let mut presentable_end = None;
    if let Some(frame) = frame.filter(|frame| frame.ticket == s.lease.ticket()
        && s.selection.as_ref().is_none_or(|p| selection_frame_allowed(p.key.range,
            s.lease.ticket(), frame.ticket, authorized, frame.pts_seconds)))
        && let Some(verified) = s.verified
    {
        let ratio = (stage.width() / frame.size.x).min(stage.height() / frame.size.y);
        let dest = Rect::from_center_size(stage.center(), frame.size * ratio);
        if dest.intersect(clip).is_positive() {
            let candidate = FrameProof::from_frame(&frame, verified);
            // Revalidate immediately before publishing the texture or making
            // the audio epoch paint-eligible. No relabel of a retired frame.
            if s.picture_current(ui.ctx(), candidate)
                && s.authorized_frame().as_ref() == Some(&frame)
            {
                painter.image(frame.texture, dest,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                if s.lease.mark_view_frame(&frame) {
                    proof = Some(candidate);
                    presented_pts = Some(frame.pts_seconds);
                    presentable_end = s.player.local_presentable_end(&frame);
                    s.last_submitted_epoch = Some(frame.decode_epoch);
                    s.positioned_after_eof = false;
                    s.resume_anchor = frame.pts_seconds;
                    if let Some(retired) = s.reproof.take() {
                        s.held_eof = retired.transport == ProofTransport::Ended;
                        s.play_on_frame = retired.transport == ProofTransport::Playing;
                    }
                    // The explicit/previous play obligation is retained until
                    // the last authorization check succeeds for this picture.
                    if proof.is_some() && s.play_on_frame {
                        if s.picture_current(ui.ctx(), candidate) {
                            s.play_on_frame = false;
                            if s.player.status() != video::Status::Ended { s.player.play(); }
                        } else {
                            proof = None;
                            presented_pts = None;
                            presentable_end = None;
                            painter.rect_filled(stage,0.0,Color32::BLACK);
                        }
                    }
                } else {
                    painter.rect_filled(stage, 0.0, Color32::BLACK);
                    s.stop(Some(PlaybackNotice::SourceChanged));
                }
            } else {
                // The proof changed before submission; keep the fresh recheck
                // pending, never cancel the successor merely for a stale frame.
                painter.rect_filled(stage, 0.0, Color32::BLACK);
            }
        }
    }
    if proof.is_none() {
        paint::line(&painter, stage.center(), Align2::CENTER_CENTER,
            t!("Loading…"), w::font(20.0 * scale), f.t.text_dim, stage.width());
    }

    let fresh_controller = player_fresh_controller(ui, bp.recording_fresh_a);
    if s.selection.is_some() {
        let range = s.selection.as_ref().expect("selection header").key.range;
        let paint_header = |s: &Session| {
            let mode = if !s.held_eof && s.player.local_selection_audio_active() { t!("Preview selection (with sound)") }
                else { t!("Preview selection (muted)") };
            let font = w::font_bold(16.0*scale);
            let label = selection_header_label(mode, range, |text|
                paint::text_width(&painter, text, font.clone()) <= area.width());
            painter.rect_filled(Rect::from_min_max(area.min,pos2(area.right(),area.top()+header)),
                0.0,Color32::BLACK);
            paint::line(&painter,pos2(area.center().x,area.top()+header*0.5),Align2::CENTER_CENTER,
                &label,font,f.t.text,area.width());
        };
        paint_header(&s);
        // Deliberate, separate local playback choices: default entry is
        // muted and paused on the verified first picture. A sound action
        // restarts the same bounded selection, never the entire movie.
        let back = s.control(3);
        bp.preferred = Some(back);
        if s.preferred {
            restore_focus(&mut bp.focus, back);
            s.preferred = false;
        }
        let sound = s.player.local_selection_audio_active();
        let sound_available = s.player.local_selection_audio_available();
        let terminal = (s.player.status() == video::Status::Ended).then(|| s.player.position());
        let timeline = proof.zip(presented_pts).and_then(|(proof, pts)|
            selection_readback(&mut s.proved_tail, proof.verified, range, pts, terminal));
        let current_picture = proof.is_some() && timeline.is_some() && s.closing.is_none();
        let sound_label = selection_sound_label(sound, s.held_eof, current_picture, sound_available);
        let transport = ButtonIntent::transport(s.player.is_paused(), s.held_eof);
        let window = SeekWindow::new(transport, range.duration_ms() as f64 / 1000.0, timeline);
        let top = layout.ordinary_buttons_top();
        let rail = Rect::from_min_max(pos2(area.left(), stage.bottom()), pos2(area.right(), top))
            .shrink2(vec2(10.0 * scale, 2.0 * scale));
        let axis = compute_sp_slider_geometry(rail_art(rail), 0.0, scale).track;
        let seek_id = s.control(7);
        let controls = [
            (9, if transport == ButtonIntent::Pause { t!("Pause") } else { t!("Play selection (muted)") },
                current_picture && (transport != ButtonIntent::Play || !sound),
                Some(if transport == ButtonIntent::Play { ButtonIntent::SelectionMuted } else { transport })),
            (1, "−5 s", current_picture, Some(ButtonIntent::SkipBack)),
            (2, "+5 s", current_picture, Some(ButtonIntent::SkipForward)),
            (10, sound_label, current_picture && sound_available && !sound, Some(ButtonIntent::SelectionSound)),
            (3, t!("Back to trim"), true, None),
        ];
        let count = controls.len();
        let frame_nr = ui.ctx().cumulative_frame_nr();
        let back_rect = layout.button_rect(top, count, count - 1, 2.0 * scale);
        let (pointer_busy, pointer_context_live, pointing_back) = playback_pointer(ui, back_rect, clip);
        let live = s.live_transport_proof();
        let targets = controls.map(|(slot, _, enabled, _)| (s.control(slot), enabled));
        let abandon = transport_focus_abandoned(&bp.focus, back, pointing_back, pointer_context_live);
        s.transport_focus.observe(&mut bp.focus, back, live, proof, abandon,
            pointer_busy || ui.ctx().will_discard(), |target| {
                s.seek_draft.is_none() && targets.iter().enumerate().any(|(i, &(id, enabled))| {
                    id == target && enabled && media_d01_visible(ui, layout.button_rect(top, count, i, 2.0 * scale), clip)
                })
            });
        let rail_ready = current_picture && visible_rail_geometry(ui, rail, axis, clip, scale).is_some();
        let navigated = bp.focus.moved || bp.focus.direction_source_id().is_some()
            || bp.focus.current == Some(back) && (bp.focus.by_pointer || bp.focus.controller_press_on(back));
        if let Some(target) = s.rail_focus.observe(bp.focus.current, back, [(seek_id, rail_ready)],
            proof.is_none(), pointer_busy || !pointer_context_live, navigated)
        {
            bp.focus.take_press();
            restore_focus(&mut bp.focus, target);
        }
        let (seek_focus, seek_pointer, seek) = edit_rail(
            &mut s.seek_draft, &mut s.seek_pointer, &mut bp.focus, ui, seek_id,
            rail, axis, clip, scale, proof, timeline, Some(window), fresh_controller,
        );
        let readback = timeline.map_or_else(|| "–:– / –:–".into(), |timeline|
            selection_time_label(timeline, s.seek_draft, |text| rail_label_fits(&painter, rail, scale, text)));
        draw_seek_rail(&painter, rail, rail, scale, &readback, timeline, s.seek_draft, seek_focus, f.t.text);
        let mut chosen = seek.map(PlaybackAction::Seek);
        for (i,(slot,label,enabled,intent)) in controls.into_iter().enumerate() {
            let rect = layout.button_rect(top, count, i, 2.0 * scale);
            let active=enabled && media_d01_visible(ui,rect,clip)
                && (slot == 3 || !seek_pointer && s.seek_draft.is_none());
            let id = s.control(slot);
            let focus_before = bp.focus.current;
            let focused_press = bp.focus.controller_press_on(id);
            let hit=shelf_hit(active,||bp.focus.item(ui,id,rect,clip,Place::Page));
            if let Some(intent) = intent {
                let sample = TimelinePointerSample::read(ui, rect, clip, hit.response.as_ref());
                let eligible = active && !bp.focus.moved && pointer_context_live && sample.live && !ui.ctx().will_discard();
                let view = proof.filter(|_| eligible && hit.response.is_some())
                    .map(|proof| ButtonView { proof, intent, rect, seek_window: Some(window) });
                let continuous = s.button_gestures[i].continues(frame_nr, view);
                let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
                let down = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on());
                let observed = visible_selection_pointer(ui, id, rect, clip, view.is_some(), clicked, down);
                let pointer_action = s.button_gestures[i].observe(frame_nr, view, sample, observed, focus_before, bp.focus.current);
                let atomic_confirm = continuous && eligible && fresh_controller && focused_press && hit.activated && !pointer_busy
                    && !hit.response.as_ref().is_some_and(|r| r.clicked());
                if chosen.is_none() && (pointer_action == Some(intent) || atomic_confirm) {
                    chosen = Some(PlaybackAction::Button(intent));
                }
            } else {
                let eligible = active && !bp.focus.moved && pointer_context_live;
                let controller = fresh_controller && focused_press && hit.activated && !pointer_busy
                    && !hit.response.as_ref().is_some_and(|r| r.clicked());
                if player_back_action(&mut s.back_pointer,ui,rect,clip,scale,s.lease.ticket(),
                    true,eligible,controller,hit.response.as_ref()) { chosen = Some(PlaybackAction::Back); }
            }
            if rect.is_positive() {
                paint::pill(ui,&f.t,rect,None,label,if active {Kind::Secondary} else {Kind::Muted},&hit,scale,None);
            }
        }
        // System B follows Gallery::cancel_playback, exactly like Back.
        let mut retired_picture = s.exit_after_controls(chosen, decoder_failure);
        if !retired_picture && let Some(action) = chosen {
            if !s.selected(&bp.media, f.app, bp.page_focus_epoch, ui.ctx()) {
                s.close();
                retired_picture = true;
            } else {
                match s.check_publication(ui.ctx(),Instant::now()) {
                    Authorization::Ready => {
                        let mut witness = s.proved_tail;
                        let terminal = (s.player.status() == video::Status::Ended)
                            .then(|| s.player.position());
                        if let Some((frame, version)) = s.authorized_frame().zip(s.verified)
                            && proof == Some(FrameProof::from_frame(&frame, version))
                            && let Some(readback) = selection_readback(
                                &mut witness, version, range, frame.pts_seconds, terminal)
                            && window == SeekWindow::new(
                                ButtonIntent::transport(s.player.is_paused(), s.held_eof),
                                range.duration_ms() as f64 / 1000.0, Some(readback))
                        {
                            if let Some((relative, resume)) = selection_position_request(action, transport, readback) {
                                retired_picture = s.selection_position(relative, resume);
                                if retired_picture {
                                    s.remember_transport_focus(action, proof, bp.focus.current);
                                }
                            } else if matches!(action, PlaybackAction::Button(ButtonIntent::SelectionMuted))
                                && transport == ButtonIntent::Play && !s.player.local_selection_audio_active()
                            {
                                s.player.set_muted(true);
                                s.player.set_volume(0.0);
                                s.selection_played = true;
                                s.selection_sound.clear();
                                s.player.play();
                            } else if let Some(result) = selection_sound_request(action,
                                || s.player.enable_local_selection_audio(&s.lease, &frame))
                            {
                                match result {
                                    Ok(()) => {
                                        s.positioned_after_eof = s.held_eof;
                                        s.held_eof = false;
                                        s.resume_anchor = range.start_ms as f64 / 1000.0;
                                        s.selection_played = true;
                                        s.play_on_frame = true;
                                        s.selection_sound.arm(s.player.local_decode_epoch());
                                    }
                                    Err(message) => {
                                        s.selection_sound.clear();
                                        f.app.toast(f.now, message, "");
                                    }
                                }
                                retired_picture = true;
                            }
                        } else {
                            retired_picture = true;
                        }
                    }
                    Authorization::Pending => { retired_picture=true; }
                    Authorization::Revoked(reason) => { s.stop(Some(reason)); retired_picture=true; }
                }
            }
        }
        if !retired_picture && let Some(presented) = proof {
            if !s.selected(&bp.media, f.app, bp.page_focus_epoch, ui.ctx()) {
                s.close();
                retired_picture = true;
            } else if !s.picture_current(ui.ctx(), presented) {
                retired_picture = true;
            }
        }
        if retired_picture || s.closing.is_some() {
            painter.rect_filled(stage,0.0,Color32::BLACK);
            paint_header(&s);
            painter.rect_filled(rail, 0.0, Color32::BLACK);
            draw_rail(&painter, rail, rail, scale, "–:– / –:–", None, None, false, f.t.text);
            s.retire_picture_intents();
        }
        if s.closing.is_none()
            && let Some(message) = s.selection_sound.observe(
                s.player.local_decode_epoch(),
                s.player.local_selection_audio_active(),
                s.player.local_selection_audio_available(),
                s.held_eof || s.reproof.is_some(),
            )
        {
            f.app.toast(f.now, message, "");
        }
        if s.closing.is_some() {
            leave_player(&mut s, bp, f, ui, Some(area));
            return true;
        }
        bp.media.local_player = Some(s);
        ui.ctx().request_repaint_after(SETTLE);
        return true;
    }

    // Keep the actual submitted PTS. A drained video bound may shorten
    // the rail before natural EOF, but it is not a presented position.
    let OrdinaryReadback { timeline, window } = OrdinaryReadback::from_submitted(
        &s.player, &mut s.proved_tail,
        proof.zip(presented_pts).map(|(proof, pts)| (proof, pts, presentable_end)),
        s.held_eof,
    );
    let audio = proof.is_some() && s.player.has_audio();
    let center_y = layout.ordinary_buttons_top();
    let rails = Rect::from_min_max(pos2(area.left(), stage.bottom()), pos2(area.right(), center_y))
        .shrink2(vec2(10.0 * scale, 2.0 * scale));
    let split = rails.left() + rails.width() * 0.72;
    let gutter = (12.0 * scale).min(rails.width() * 0.05);
    let seek_rail = Rect::from_min_max(rails.min, pos2(split - gutter, rails.bottom()));
    let volume_rail = Rect::from_min_max(pos2(split + gutter, rails.top()), rails.max);
    let axis = |rail| compute_sp_slider_geometry(rail_art(rail), 0.0, scale).track;
    let volume = audio.then(|| RailRange::from_readback(f64::from(s.player.volume()), 1.0)).flatten();
    let seek_id = s.control(7);
    let volume_id = s.control(8);
    let transport = window.transport;
    let mute = s.player.muted();
    let controls = [
        (0, if transport == ButtonIntent::Pause { t!("Pause") } else { t!("Play") }, (transport != ButtonIntent::Pause && proof.is_some()) || timeline.is_some(), Some(transport)),
        (1, "−5 s", timeline.is_some(), Some(ButtonIntent::SkipBack)),
        (2, "+5 s", timeline.is_some(), Some(ButtonIntent::SkipForward)),
        (5, if mute { t!("Unmute") } else { t!("Mute") }, audio, Some(ButtonIntent::Mute { was_muted: mute })),
        (3, t!("Back"), true, None),
    ];
    let count = controls.len();
    let back_id = s.control(3);
    let back_rect = layout.button_rect(center_y, count, count - 1, 2.0 * scale);
    let frame_nr = ui.ctx().cumulative_frame_nr();
    let (pointer_busy, pointer_context_live, pointing_back) = playback_pointer(ui, back_rect, clip);
    let live = s.live_transport_proof();
    let targets = controls.map(|(slot, _, enabled, _)| (s.control(slot), enabled));
    let abandon = transport_focus_abandoned(&bp.focus, back_id, pointing_back, pointer_context_live);
    s.transport_focus.observe(&mut bp.focus, back_id, live, proof, abandon,
        pointer_busy || ui.ctx().will_discard(), |target| {
            s.seek_draft.is_none() && s.volume_draft.is_none()
                && targets.iter().enumerate().any(|(i, &(id, enabled))| {
                    id == target && enabled
                        && media_d01_visible(ui, layout.button_rect(center_y, count, i, 2.0 * scale), clip)
                })
        });
    let navigated = bp.focus.moved || bp.focus.direction_source_id().is_some() || pointing_back
        || bp.focus.current == Some(back_id) && (bp.focus.by_pointer || bp.focus.controller_press_on(back_id));
    let eligible = |rail| visible_rail_geometry(ui, rail, axis(rail), clip, scale).is_some();
    let rails_ready = [
        (seek_id, proof.is_some() && timeline.is_some() && eligible(seek_rail)),
        (volume_id, volume.is_some() && eligible(volume_rail)),
    ];
    if let Some(target) = s.rail_focus.observe(bp.focus.current, back_id, rails_ready,
        proof.is_none() && s.closing.is_none(), pointer_busy || !pointer_context_live, navigated)
    {
        // Recovery is reveal-only. Even a stored A edge must not edit yet.
        bp.focus.take_press();
        restore_focus(&mut bp.focus, target);
    }
    let (seek_focus, seek_pointer, seek) = edit_rail(
        &mut s.seek_draft, &mut s.seek_pointer, &mut bp.focus, ui, seek_id, seek_rail, axis(seek_rail), clip, scale, proof, timeline, Some(window), fresh_controller,
    );
    let (volume_focus, volume_pointer, changed_volume) = edit_rail(
        &mut s.volume_draft, &mut s.volume_pointer, &mut bp.focus, ui, volume_id, volume_rail, axis(volume_rail), clip, scale, proof, volume, None, fresh_controller,
    );
    if volume_pointer { s.seek_draft = None; }
    // has_audio() also goes false without an output device. Do not claim
    // that the stream has no audio track or that an unproved picture is live.
    let unavailable = (proof.is_some() && volume.is_none()).then(|| t!("Unavailable"));
    let (seek_label, volume_label) = unavailable.map_or((seek_rail, volume_rail), |reason|
        unavailable_rail_labels(&painter, seek_rail, volume_rail, scale,
            reason, timeline, s.seek_draft.is_some()));
    let seek_fits = |text: &str| rail_label_fits(&painter, seek_label, scale, text);
    let volume_fits = |text: &str| rail_label_fits(&painter, volume_label, scale, text);
    let timestamp = if let Some(timeline) = timeline {
        ordinary_time_label(timeline, s.seek_draft, seek_fits)
    } else {
        "–:– / –:–".into()
    };
    let audio_text = if let Some(volume) = volume {
        ordinary_volume_label(t!("Volume"), volume.position, s.volume_draft, volume_fits)
    } else if let Some(reason) = unavailable {
        rail_value_label(t!("Volume"), " · ", reason, volume_fits)
    } else {
        t!("Volume").into()
    };
    draw_seek_rail(&painter, seek_rail, seek_label, scale, &timestamp, timeline, s.seek_draft, seek_focus, f.t.text);
    draw_rail(&painter, volume_rail, volume_label, scale, &audio_text, volume, s.volume_draft, volume_focus, f.t.text);

    bp.preferred = Some(if proof.is_some() { s.control(0) } else { back_id });
    if s.preferred && proof.is_some() {
        let back_ready = !bp.focus.moved && !pointer_busy && pointer_context_live
            && !ui.ctx().will_discard() && s.lease.ticket() != 0
            && media_d01_visible(ui, back_rect, clip);
        prefer_ordinary_transport(&mut bp.focus, s.control(0), back_id, [seek_id, volume_id], back_ready);
        s.preferred = false;
    }
    let mut action = if volume_pointer {
        changed_volume.map(|v| PlaybackAction::Volume(v as f32))
    } else if seek_pointer {
        seek.map(PlaybackAction::Seek)
    } else {
        seek.map(PlaybackAction::Seek).or_else(|| changed_volume.map(|v| PlaybackAction::Volume(v as f32)))
    };
    for (i, (slot, label, enabled, intent)) in controls.into_iter().enumerate() {
        let rect = layout.button_rect(center_y, count, i, 2.0 * scale);
        let active = enabled && media_d01_visible(ui, rect, clip)
            && (!seek_pointer && !volume_pointer && s.seek_draft.is_none() && s.volume_draft.is_none() || slot == 3);
        let id = s.control(slot);
        let focus_before = bp.focus.current;
        // The launcher already owns A/Enter as a one-shot edge. Never treat
        // an unsealed egui click as that independent non-pointer path.
        let focused_press = bp.focus.controller_press_on(id);
        let hit = shelf_hit(active, || bp.focus.item(ui, id, rect, clip, Place::Page));
        if let Some(intent) = intent {
            let sample = TimelinePointerSample::read(ui, rect, clip, hit.response.as_ref());
            let eligible = active && !bp.focus.moved && pointer_context_live && sample.live && !ui.ctx().will_discard();
            let view = proof.filter(|_| eligible && hit.response.is_some())
                .map(|proof| ButtonView { proof, intent, rect,
                    seek_window: intent.uses_ordinary_seek_window().then_some(window) });
            let primary_click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
            let down_on = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on());
            let observed = visible_selection_pointer(ui, id, rect, clip, view.is_some(), primary_click, down_on);
            let continuous = s.button_gestures[i].continues(frame_nr, view);
            let pointer_action = s.button_gestures[i].observe(
                frame_nr, view, sample, observed, focus_before, bp.focus.current,
            );
            let atomic_confirm = continuous && eligible && fresh_controller && focused_press && hit.activated && !pointer_busy
                && !hit.response.as_ref().is_some_and(|r| r.clicked());
            if action.is_none() {
                action = pointer_action.or_else(|| atomic_confirm.then_some(intent)).map(PlaybackAction::Button);
            }
        } else {
            let eligible = active && !bp.focus.moved && pointer_context_live;
            let controller = fresh_controller && focused_press && hit.activated && !pointer_busy
                && !hit.response.as_ref().is_some_and(|r| r.clicked());
            if player_back_action(&mut s.back_pointer,ui,rect,clip,scale,s.lease.ticket(),
                false,eligible,controller,hit.response.as_ref()) { action=Some(PlaybackAction::Back); }
        }
        if rect.is_positive() {
            let kind = if active { Kind::Secondary } else { Kind::Muted };
            paint::pill(ui, &f.t, rect, None, label, kind, &hit, scale, None);
        }
    }

    let mut retired_picture = s.exit_after_controls(action, decoder_failure);
    if !retired_picture {
        if let Some(action) = action {
            // Do not commit a gesture after selection, owner, index proof
            // or decode generation changed, even in the release frame.
            if !s.selected(&bp.media, f.app, bp.page_focus_epoch, ui.ctx()) {
                s.close();
            } else {
                match s.check_publication(ui.ctx(), Instant::now()) {
                    Authorization::Ready => {
                        let latest = s.authorized_frame().zip(s.verified);
                        let latest_proof = latest.map(|(frame, version)| FrameProof::from_frame(&frame, version));
                        let latest_window = action.uses_ordinary_seek_window().then(|| {
                            let mut witness = s.proved_tail;
                            OrdinaryReadback::from_submitted(&s.player, &mut witness,
                                latest.zip(latest_proof).map(|((frame, _), proof)|
                                    (proof, frame.pts_seconds, s.player.local_presentable_end(&frame))),
                                s.held_eof).window
                        });
                        let current = action.receipt_current(proof, latest_proof, window, latest_window);
                        if current {
                            s.playback_action(action, timeline);
                            s.remember_transport_focus(action, proof, bp.focus.current);
                        }
                        let after = s.authorized_frame().zip(s.verified)
                            .map(|(frame, version)| FrameProof::from_frame(&frame, version));
                        if after != proof || !current {
                            // Both a committed seek/restart and an independently
                            // retired receipt invalidate the old presentation.
                            retired_picture=true;
                            s.seek_draft = None;
                            s.volume_draft = None;
                            s.seek_pointer = Default::default();
                            s.volume_pointer = Default::default();
                            s.button_gestures = Default::default();
                        }
                    }
                    Authorization::Pending => {
                        retired_picture=true;
                        s.seek_draft = None; s.volume_draft = None;
                        s.seek_pointer = Default::default(); s.volume_pointer = Default::default();
                        s.button_gestures = Default::default();
                    }
                    Authorization::Revoked(reason) => {
                        retired_picture=true;
                        s.stop(Some(reason));
                    }
                }
            }
        }
    }

    // The picture was submitted earlier in this pass. Back or a late
    // selected-scope retirement must erase it in that *same* pass, just as
    // selection preview does. Never leave it on the 120ms live cadence.
    if !retired_picture && s.closing.is_none() && let Some(presented) = proof {
        if !s.selected(&bp.media, f.app, bp.page_focus_epoch, ui.ctx()) {
            s.close();
            retired_picture = true;
        } else if !s.picture_current(ui.ctx(), presented) {
            retired_picture = true;
        }
    }
    let closing = s.closing.is_some();
    if closing || retired_picture {
        s.retire_picture_intents();
        painter.rect_filled(stage, 0.0, Color32::BLACK);
        // The same submitted-pass retirement also retires its visible time
        // and slider readback, not just the old texture above them.
        painter.rect_filled(rails,0.0,Color32::BLACK);
        draw_rail(&painter,seek_rail,seek_rail,scale,"–:– / –:–",None,None,false,f.t.text);
        draw_rail(&painter,volume_rail,volume_rail,scale,t!("Volume"),None,None,false,f.t.text);
    }
    if closing {
        leave_player(&mut s, bp, f, ui, Some(area));
        return true;
    }
    // Renew even while paused, with no unbounded queue or hidden audio.
    bp.media.local_player = Some(s);
    ui.ctx().request_repaint_after(if authorized && !closing { Duration::from_millis(120) } else { SETTLE });
    true
}

#[cfg(test)]
mod tests{
use crate::test_textures::FrameTextures;
    use super::*;
    #[test] fn admission_needs_provider_consumer_and_private_scope(){
        for p in [false,true]{for c in [false,true]{for o in [false,true]{
            assert_eq!(admitted(p,c,o),p&&c&&o);
        }}}
        assert!(!can_offer(None,false));assert!(!can_offer(None,true));
    }
    #[test]
    fn w53_only_explicit_selection_sound_reports_native_refusal() {
        let sound = PlaybackAction::Button(ButtonIntent::SelectionSound);
        assert_eq!(selection_sound_request(sound, || false), Some(Err(t!("Selection audio unavailable"))));
        assert_eq!(selection_sound_request(sound, || true), Some(Ok(())));
        for other in [PlaybackAction::Back, PlaybackAction::Seek(0.0),
            PlaybackAction::Button(ButtonIntent::SelectionMuted)] {
            assert_eq!(selection_sound_request(other, || panic!("unexpected audio grant")), None);
        }
    }

    #[test]
    fn w53_m30ze_selection_sound_async_retirement_reports_unavailable_once() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let theme = ui::Theme::aurora();
        let range = ClipTrimRangeMs { start_ms: 1_000, end_ms: 2_000 };
        let mut focus = crate::bigpicture::focus::Focus::default();
        let sound_action = PlaybackAction::Button(ButtonIntent::SelectionSound);

        for (locale, expected) in [
            (i18n::Lang::English, "Selection audio unavailable"),
            (i18n::Lang::SimplifiedChinese, "所选片段的音频不可用"),
        ] {
            crate::builtin::with_language(locale, || {
                assert_eq!(t!("Selection audio unavailable"), expected);

                for scale in [1.0_f32, 1.5_f32] {
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0 / scale, 1080.0 / scale));
                    let layout = PlayerLayout::new(screen, screen, scale, true).unwrap();
                    let top = layout.ordinary_buttons_top();
                    let sound_rect = layout.button_rect(top, 5, 3, 2.0 * scale);
                    assert!(sound_rect.is_positive() && screen.contains_rect(sound_rect));
                    assert!(sound_rect.height() >= 44.0);

                    let mut run_frame = |notice: &mut SelectionSoundNotice,
                                         epoch: Option<u64>,
                                         active: bool,
                                         available: bool,
                                         held_eof: bool,
                                         reproof: bool,
                                         request_sound: bool| -> Option<&'static str> {
                        let mut input = egui::RawInput {
                            focused: true,
                            screen_rect: Some(screen),
                            ..Default::default()
                        };
                        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut emitted = None;
                        let mut out = ctx.run_ui(input, |ui| {
                            focus.begin(ui, None, false);
                            let mode = if !held_eof && active {
                                t!("Preview selection (with sound)")
                            } else {
                                t!("Preview selection (muted)")
                            };
                            let font = w::font_bold(16.0 * scale);
                            let header_text = selection_header_label(mode, range, |text| {
                                paint::text_width(ui.painter(), text, font.clone()) <= screen.width()
                            });
                            assert!(!header_text.is_empty());
                            paint::line(
                                ui.painter(),
                                pos2(screen.center().x, screen.top() + layout.header * 0.5),
                                Align2::CENTER_CENTER,
                                &header_text,
                                font,
                                theme.text,
                                screen.width(),
                            );
                            let label = selection_sound_label(active, held_eof, true, available);
                            let enabled = available && !active;
                            let id = Id::new(("w53-m30ze-sound", locale as u8, scale.to_bits()));
                            let hit = shelf_hit(enabled, || focus.item(ui, id, sound_rect, screen, Place::Page));
                            paint::pill(
                                ui,
                                &theme,
                                sound_rect,
                                None,
                                label,
                                if enabled { Kind::Secondary } else { Kind::Muted },
                                &hit,
                                scale,
                                None,
                            );
                            if request_sound {
                                assert_eq!(selection_sound_request(sound_action, || true), Some(Ok(())));
                                notice.arm(epoch);
                            }
                            emitted = notice.observe(epoch, active, available, held_eof || reproof);
                            focus.end(&[id], id);
                        });
                        textures.finish(&mut out);
                        assert!(!out.shapes.is_empty());
                        emitted
                    };

                    // Without an explicit SelectionSound request, unavailable audio never toasts.
                    let mut notice = SelectionSoundNotice::default();
                    let mut toasts: Vec<&'static str> = Vec::new();
                    if let Some(m) = run_frame(&mut notice, Some(3), false, false, false, false, false) {
                        toasts.push(m);
                    }
                    assert!(toasts.is_empty());
                    assert_eq!(selection_sound_label(false, false, true, false), expected);

                    // Explicit SelectionSound armed on epoch 4: stays silent while active,
                    // then notifies exactly once on asynchronous retirement to !active && !available.
                    if let Some(m) = run_frame(&mut notice, Some(4), true, true, false, false, true) {
                        toasts.push(m);
                    }
                    assert!(toasts.is_empty());
                    assert_eq!(selection_sound_label(true, false, true, true), t!("Preview selection (with sound)"));
                    if let Some(m) = run_frame(&mut notice, Some(4), false, false, false, false, false) {
                        toasts.push(m);
                    }
                    assert_eq!(toasts, vec![expected]);
                    assert_eq!(selection_sound_label(false, false, true, false), expected);
                    // Subsequent frames or re-arming in the same session never notify a second time.
                    if let Some(m) = run_frame(&mut notice, Some(4), false, false, false, false, false) {
                        toasts.push(m);
                    }
                    if let Some(m) = run_frame(&mut notice, Some(5), false, false, false, false, true) {
                        toasts.push(m);
                    }
                    assert_eq!(toasts, vec![expected]);

                    // Clean audio completion (!active && available) does not toast, and a later
                    // explicit request in the same session can still report an actual async failure once.
                    let mut clean = SelectionSoundNotice::default();
                    assert_eq!(run_frame(&mut clean, Some(4), true, true, false, false, true), None);
                    assert_eq!(run_frame(&mut clean, Some(4), false, true, false, false, false), None);
                    assert_eq!(run_frame(&mut clean, Some(5), false, false, false, false, true), Some(expected));
                    assert_eq!(run_frame(&mut clean, Some(5), false, false, false, false, false), None);

                    // HoldEnd, reproof, user pause/seek/close, epoch change and revoked lease all
                    // retire the in-flight request without emitting a toast.
                    for (held_eof, reproof, clear_before, observed_epoch) in [
                        (true, false, false, Some(4)),
                        (false, true, false, Some(4)),
                        (false, false, true, Some(4)),
                        (false, false, false, Some(5)),
                        (false, false, false, None),
                    ] {
                        let mut retired = SelectionSoundNotice::default();
                        assert_eq!(run_frame(&mut retired, Some(4), true, true, false, false, true), None);
                        if clear_before {
                            retired.clear();
                        }
                        assert_eq!(run_frame(&mut retired, observed_epoch, false, false, held_eof, reproof, false), None);
                        assert_eq!(run_frame(&mut retired, Some(4), false, false, false, false, false), None);
                    }

                    // Closing/reopening or switching source starts a fresh session with no leaked state.
                    let mut reopened = SelectionSoundNotice::default();
                    assert_eq!(run_frame(&mut reopened, Some(1), false, false, false, false, false), None);
                    assert_eq!(run_frame(&mut reopened, Some(2), true, true, false, false, true), None);
                    assert_eq!(run_frame(&mut reopened, Some(2), false, false, false, false, false), Some(expected));
                    assert_eq!(run_frame(&mut reopened, Some(2), false, false, false, false, false), None);
                }
            });
        }
    }

    fn button_view(ticket: u64, epoch: u64, pts: f64, seq: u64, intent: ButtonIntent) -> ButtonView {
        let frame = video::LocalDecodedFrame {
            ticket, decode_epoch: epoch, sequence: seq, pts_seconds: pts,
            texture: egui::TextureId::Managed(0), size: vec2(32.0, 18.0),
        };
        ButtonView {
            proof: FrameProof::from_frame(&frame, Version(1, 2, 3, 4, 5)),
            intent,
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(60.0, 30.0)),
            seek_window: None,
        }
    }

    fn synthetic_local_frame(ticket: u64, epoch: u64, sequence: u64, pts_seconds: f64) -> video::LocalDecodedFrame {
        video::LocalDecodedFrame {
            ticket, decode_epoch: epoch, sequence, pts_seconds,
            texture: egui::TextureId::Managed(0), size: vec2(32.0, 18.0),
        }
    }

    #[test]
    fn w52_media_wake_generation_retires_original_lease_not_return_scope() {
        use crate::odin_resume::{Action, Input};
        let (input, transition) = Input::test_pair();
        let (other, _other_transition) = Input::test_pair();
        let original = PlaybackWake::from_observation(7, Some(input.clone())).unwrap();
        assert!(original.current_at(7, Some(&input)));
        assert!(!original.current_at(7, Some(&other)), "equal initial counters are not the same monitor");
        assert!(!original.current_at(7, None));
        assert!(!original.current_at(8, Some(&input)), "completed wake without a painted prepare");
        transition(Action::PrepareForSleep);
        assert!(!original.current_at(7, Some(&input)));
        assert!(PlaybackWake::from_observation(7, Some(input.clone())).is_none());
        transition(Action::Resume);
        assert!(!original.current_at(7, Some(&input)), "unobserved prepare/resume cannot resurrect");
        let new = PlaybackWake::from_observation(8, Some(input.clone())).unwrap();
        assert!(new.current_at(8, Some(&input)));
        transition(Action::MonitorLost);
        assert!(!new.current_at(8, Some(&input)));
        transition(Action::Reconnected);
        assert!(!new.current_at(8, Some(&input)));
        // Other Linux platforms without an Odin monitor retain existing
        // visibility watchdog admission, still fenced by any known wake.
        let portable = PlaybackWake::from_observation(7, None).unwrap();
        assert!(portable.current_at(7, None));
        assert!(!portable.current_at(8, None));
        assert!(!portable.current_at(7, Some(&input)));
    }

    #[test]
    fn w52_media_wake_watch_detects_late_first_poll_prepare_and_monitor_loss() {
        use crate::odin_resume::{Action, Input};
        use std::{future::Future, task::{Context, Poll, Waker}};
        let mut cx = Context::from_waker(Waker::noop());
        let (input, transition) = Input::test_pair();
        let stamp = input.stamp();
        let mut wait = Box::pin(wait_for_playback_boundary(input.clone(), stamp));
        assert!(matches!(wait.as_mut().poll(&mut cx), Poll::Pending));
        transition(Action::PrepareForSleep);
        assert!(matches!(wait.as_mut().poll(&mut cx), Poll::Ready(())));

        // Producer can publish the entire wake before this task runs. The
        // previous exact receipt is still retired, never rearmed.
        transition(Action::Resume);
        let stamp = input.stamp();
        let mut late = Box::pin(wait_for_playback_boundary(input.clone(), stamp));
        transition(Action::PrepareForSleep);
        transition(Action::Resume);
        assert!(matches!(late.as_mut().poll(&mut cx), Poll::Ready(())));

        let mut closed = Box::pin(wait_for_playback_boundary(input.clone(), input.stamp()));
        assert!(matches!(closed.as_mut().poll(&mut cx), Poll::Pending));
        drop(transition);
        assert!(matches!(closed.as_mut().poll(&mut cx), Poll::Ready(())));
    }

    #[test]
    fn w52_media_wake_and_back_retire_receipt_only_once() {
        use std::cell::Cell;
        let retired = AtomicBool::new(false);
        let calls = Cell::new(0);
        let effect = || calls.set(calls.get() + 1);
        retire_wake_once(&retired, effect);
        assert!(retired.load(Ordering::Acquire));
        retire_wake_once(&retired, effect);
        assert_eq!(calls.get(), 1);
        let closed_by_back = AtomicBool::new(true);
        retire_wake_once(&closed_by_back, effect);
        assert_eq!(calls.get(), 1, "late monitor cannot wake a cancelled player");
        let fresh_explicit_visit = AtomicBool::new(false);
        retire_wake_once(&fresh_explicit_visit, effect);
        assert_eq!(calls.get(), 2, "only a new explicit ticket has its own retirement");
    }

    #[test]
    fn w52_media_reproof_paused_playing_eof_require_new_decode_epoch() {
        let old_version = Version(1,2,3,4,5);
        let new_version = Version(1,2,3,4,6);
        let old = synthetic_local_frame(7,3,8,2.5);
        let fresh = synthetic_local_frame(7,4,9,2.5);
        assert_ne!(FrameProof::from_frame(&old,old_version), FrameProof::from_frame(&old,new_version));
        for (paused,ended,pending,held,positioned,mode) in [
            (true,false,false,false,false,ProofTransport::Paused),
            (false,false,false,false,false,ProofTransport::Playing),
            (false,true,false,false,false,ProofTransport::Ended),
            (true,false,false,true,false,ProofTransport::Ended),
            (true,true,true,false,false,ProofTransport::Playing), // explicit replay awaiting new frame
            (true,true,false,false,true,ProofTransport::Paused), // second seek after EOF, stale backend status
        ] {
            let mut retired = ProofRetirement::new(ProofTransport::capture(paused,ended,pending,held,positioned),
                old.pts_seconds,Some(old.decode_epoch)).unwrap();
            assert_eq!(retired.transport,mode);
            assert_eq!(retired.anchor,2.5);
            assert!(!retired.accepts(7,&fresh), "no accepted reset yet");
            retired.seek_issued=true;
            assert!(!retired.accepts(7,&old), "same old epoch cannot acquire new proof");
            assert!(retired.accepts(7,&fresh));
            assert!(!retired.accepts(7,&synthetic_local_frame(7,4,0,2.5)));
            assert!(!retired.accepts(7,&synthetic_local_frame(7,4,9,f64::NAN)));
            assert!(!retired.accepts(7,&synthetic_local_frame(8,4,9,2.5)));
        }
        assert!(ProofRetirement::new(ProofTransport::Paused,f64::NAN,Some(3)).is_none());
        let mut repeated = ProofRetirement::new(ProofTransport::Paused,3.0,Some(3)).unwrap();
        repeated.retain_epoch(Some(4));
        repeated.retain_epoch(Some(2)); // older result cannot lower the barrier
        repeated.retain_epoch(None);
        repeated.seek_issued=true;
        assert_eq!(repeated.retired_epoch,Some(4));
        assert!(!repeated.accepts(7,&fresh));
        assert!(repeated.accepts(7,&synthetic_local_frame(7,5,10,3.0)));
        assert_eq!(repeated.transport,ProofTransport::Paused);
        assert_eq!(ButtonIntent::transport(true,true),ButtonIntent::Replay);
        assert_eq!(ButtonIntent::transport(true,false),ButtonIntent::Play);
    }

    #[test]
    fn w52_media_reproof_late_button_and_rail_recovery_do_not_autoplay() {
        let prior = button_view(7,3,2.5,8,ButtonIntent::Play);
        let mut successor = button_view(7,4,2.5,9,ButtonIntent::Play);
        successor.proof.verified=Version(1,2,3,4,6);
        let focus = Some(Id::new("reproof-transport"));
        let idle=mouse_button(false,false);
        let press=mouse_button(true,true);
        let release=mouse_button(false,false);
        let mut gesture=ButtonGesture::default();
        assert_eq!(gesture.observe(1,Some(prior),idle,(false,false),focus,focus),None);
        assert_eq!(gesture.observe(2,Some(prior),press,(false,true),focus,focus),None);
        assert_eq!(gesture.observe(3,None,idle,(false,false),focus,focus),None);
        assert_eq!(gesture.observe(4,Some(successor),release,(true,false),focus,focus),None);
        assert_eq!(gesture.observe(5,Some(successor),idle,(false,false),focus,focus),None);
        assert_eq!(gesture.observe(6,Some(successor),press,(false,true),focus,focus),None);
        assert_eq!(gesture.observe(7,Some(successor),release,(true,false),focus,focus),Some(ButtonIntent::Play));
        let mut recovery=RailFocusRecovery::default();
        let rail=Id::new("reproof-seek"); let volume=Id::new("reproof-volume");
        let back=Id::new("reproof-back");
        assert_eq!(recovery.observe(Some(rail),back,[(rail,false),(volume,false)],true,false,false),None);
        assert_eq!(recovery.observe(Some(back),back,[(rail,true),(volume,true)],false,true,false),None);
        assert_eq!(recovery.observe(Some(back),back,[(rail,true),(volume,true)],false,false,false),Some(rail));
        assert_eq!(recovery.observe(Some(back),back,[(rail,true),(volume,true)],false,false,false),None);
    }

    #[test]
    fn w51_player_back_receipt_is_bound_to_session_geometry_even_before_picture() {
        let rect=Rect::from_min_size(pos2(500.0,40.0),vec2(100.0,44.0));
        let geometry=|r|TimelineGeometry::new(r,r,1.06,1.42).unwrap();
        let old=BackView{ticket:7,selection:false,geometry:geometry(rect)};
        let moved=BackView{geometry:geometry(rect.translate(vec2(3.0,0.0))),..old};
        let other=BackView{ticket:8,..old};
        let selection=BackView{selection:true,..old};
        let idle=TimelinePointerSample{live:true,..Default::default()};
        let down=TimelinePointerSample{pressed:true,down:true,captured_press:true,..idle};
        let up=TimelinePointerSample{released_x:Some(520.0),..idle};
        for changed in [moved,other,selection] {
            let mut pointer=TimelinePointer::default();
            pointer.observe(1,Some(old),idle);
            pointer.observe(2,Some(old),down);
            assert_eq!(pointer.observe(3,Some(changed),up).committed_x,None);
            pointer.observe(4,Some(changed),idle);
            pointer.observe(5,Some(changed),down);
            assert_eq!(pointer.observe(6,Some(changed),up).committed_x,Some(520.0));
        }
    }

    fn mouse_button(pressed: bool, down: bool) -> TimelinePointerSample {
        TimelinePointerSample { live: true, pressed, down, ..Default::default() }
    }

    #[test]
    fn w52_player_transport_touch_release_keeps_original_contact() {
        let a = (egui::TouchDeviceId(1), egui::TouchId(4));
        let b = (egui::TouchDeviceId(1), egui::TouchId(5));
        let other_device = (egui::TouchDeviceId(2), egui::TouchId(4));
        let idle = mouse_button(false, false);
        let press = TimelinePointerSample {
            pressed: true, down: true, touch: Some(a), touch_start: true, ..idle
        };
        let end = TimelinePointerSample { touch: Some(a), touch_end: true, ..idle };
        let focus = Some(Id::new("transport-own-contact"));
        for intent in [ButtonIntent::Pause, ButtonIntent::SkipForward, ButtonIntent::SelectionSound] {
            let view = Some(button_view(7, 2, 1.0, 1, intent));
            for (release, expected) in [
                (end, Some(intent)),
                (TimelinePointerSample { touch: Some(b), ..end }, None),
                (TimelinePointerSample { touch: Some(other_device), ..end }, None),
                (TimelinePointerSample { touch_end: false, ..end }, None),
                (TimelinePointerSample { live: false, ..end }, None),
                (idle, None),
            ] {
                let mut gesture = ButtonGesture::default();
                assert_eq!(gesture.observe(1, view, idle, (false, false), focus, focus), None);
                assert_eq!(gesture.observe(2, view, press, (false, true), focus, focus), None);
                assert_eq!(gesture.observe(3, view, mouse_button(false, true), (false, true), focus, focus), None);
                assert_eq!(gesture.observe(4, view, release, (true, false), focus, focus), expected);
                assert_eq!(gesture.observe(5, view, end, (true, false), focus, focus), None);
            }
            let mut gesture = ButtonGesture::default();
            gesture.observe(1, view, idle, (false, false), focus, focus);
            let tap = TimelinePointerSample { pressed: true, touch_start: true, ..end };
            assert_eq!(gesture.observe(2, view, tap, (true, false), focus, focus), Some(intent));
        }
    }

    #[test]
    fn w34_clip_buttons_keep_the_original_obligation_across_pts_and_natural_end() {
        let pause = ButtonIntent::transport(false, false);
        let play = ButtonIntent::transport(true, false);
        let replay = ButtonIntent::transport(true, true);
        assert_eq!(pause, ButtonIntent::Pause);
        assert_eq!(play, ButtonIntent::Play);
        assert_eq!(replay, ButtonIntent::Replay);
        let mut gesture = ButtonGesture::default();
        let focus = Some(Id::new("test-transport"));
        let start = button_view(7, 3, 6.0, 8, pause);
        let later = button_view(7, 3, 6.9, 9, pause);
        let ended = button_view(7, 3, 7.0, 10, replay);
        assert_eq!(start, later, "normal PTS/sequence advance must not revoke the witness");
        let mut step = |nr, view, pressed, pointer: (bool, bool)| {
            gesture.observe(nr, Some(view), mouse_button(pressed, pointer.1), pointer, focus, focus)
        };
        assert_eq!(step(1, start, false, (false, false)), None);
        assert_eq!(step(2, start, true, (false, true)), None);
        assert_eq!(step(3, later, false, (true, false)), Some(pause));
        assert_eq!(step(4, start, true, (false, true)), None);
        assert_eq!(step(5, ended, false, (true, false)), None, "Pause cannot turn into replay");
        assert_eq!(step(6, ended, true, (false, true)), None);
        assert_eq!(step(7, ended, false, (true, false)), Some(replay));
        let paused = button_view(7, 3, 6.0, 8, play);
        assert_eq!(step(8, paused, false, (false, false)), None);
        assert_eq!(step(9, ended, true, (true, false)), None, "a same-batch tap cannot target a different last-painted action");
        assert_eq!(step(10, paused, false, (false, false)), None);
        assert_eq!(step(11, paused, true, (false, true)), None);
        assert_eq!(step(12, paused, false, (true, false)), Some(play));
    }

    #[test]
    fn w34_clip_buttons_revoke_on_ticket_epoch_authorization_focus_or_mute_change() {
        let source = ButtonIntent::Mute { was_muted: false };
        let current = button_view(7, 3, 1.0, 1, source);
        let focus = Some(Id::new("test-mute"));
        let away = Some(Id::new("test-other"));
        let mut other_verified = current;
        other_verified.proof.verified = Version(2, 2, 3, 4, 5);
        for (replacement, new_focus) in [
            (Some(button_view(8, 3, 1.0, 1, source)), focus),
            (Some(button_view(7, 4, 1.0, 1, source)), focus),
            (Some(other_verified), focus),
            (None, focus),
            (Some(current), away),
            (Some(button_view(7, 3, 1.0, 1, ButtonIntent::Mute { was_muted: true })), focus),
        ] {
            let mut gesture = ButtonGesture::default();
            assert_eq!(gesture.observe(1, Some(current), mouse_button(false, false), (false, false), focus, focus), None);
            assert_eq!(gesture.observe(2, Some(current), mouse_button(true, true), (false, true), focus, focus), None);
            assert_eq!(gesture.observe(3, replacement, mouse_button(false, true), (false, true), new_focus, new_focus), None);
            assert_eq!(gesture.observe(4, Some(current), mouse_button(false, false), (true, false), focus, focus), None,
                "restoring the old state must not revive its held receipt");
        }
        let mut gesture = ButtonGesture::default();
        assert_eq!(gesture.observe(1, Some(current), mouse_button(false, false), (false, false), away, away), None);
        assert_eq!(gesture.observe(2, Some(current), mouse_button(true, true), (false, true), away, focus), None);
        assert_eq!(gesture.observe(3, Some(current), mouse_button(false, false), (true, false), focus, focus), Some(source));
        assert_eq!(gesture.observe(3, Some(current), mouse_button(false, false), (true, false), focus, focus), None);
        assert_eq!(gesture.observe(4, Some(current), mouse_button(true, true), (false, true), focus, focus), None);
        assert_eq!(gesture.observe(6, Some(current), mouse_button(false, false), (true, false), focus, focus), None,
            "a hidden or unpainted frame breaks the held receipt");
    }

    #[test]
    fn w52_seek_restore_retires_held_rail_and_keyboard_draft_at_eof_or_window_change() {
        let proof = FrameProof { ticket: 11, decode_epoch: 3, verified: Version(1, 2, 3, 4, 5) };
        let geometry = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 20.0));
        let timeline = RailRange::from_readback(5.0, 10.0);
        let playing = SeekWindow::new(ButtonIntent::Pause, 10.0, timeline);
        let base = RailView {
            proof, geometry: TimelineGeometry::new(geometry, geometry, 1.0, 1.0).unwrap(),
            duration_bits: 10.0_f64.to_bits(), seek_window: Some(playing),
        };
        let idle = TimelinePointerSample { live: true, ..Default::default() };
        let contact = (egui::TouchDeviceId(1), egui::TouchId(4));
        let press = TimelinePointerSample {
            pressed: true, down: true, captured_press: true, touch: Some(contact), touch_start: true, ..idle
        };
        let up = TimelinePointerSample { released_x: Some(40.0), touch: Some(contact), touch_end: true, ..idle };
        let draft = RailDraft { view: base, input: RailInput::Keys, target: 4.0 };
        assert_eq!(draft.current(Some(base)).map(|draft| draft.target), Some(4.0));
        for replacement in [
            Some(RailView { seek_window: Some(SeekWindow::new(ButtonIntent::Replay, 10.0, timeline)), ..base }),
            Some(RailView { seek_window: Some(SeekWindow::new(ButtonIntent::Play, 10.0, timeline)), ..base }),
            Some(RailView { seek_window: Some(SeekWindow::new(ButtonIntent::Pause, 11.0, timeline)), ..base }),
            Some(RailView { seek_window: Some(SeekWindow::new(ButtonIntent::Pause, 10.0,
                RailRange::from_readback(5.0, 9.0))), duration_bits: 9.0_f64.to_bits(), ..base }),
            Some(RailView { proof: FrameProof { ticket: 12, ..proof }, ..base }),
            Some(RailView { proof: FrameProof { decode_epoch: 4, ..proof }, ..base }),
            Some(RailView { proof: FrameProof { verified: Version(2, 2, 3, 4, 5), ..proof }, ..base }),
            None,
        ] {
            assert!(draft.current(replacement).is_none());
            let mut pointer = TimelinePointer::default();
            pointer.observe(1, Some(base), idle);
            assert!(pointer.observe(2, Some(base), press).started);
            let rejected = pointer.observe(3, replacement, up);
            assert!(!rejected.continuous);
            assert_eq!(rejected.committed_x, None);
            let ready = replacement.or(Some(base));
            pointer.observe(4, ready, idle);
            assert!(pointer.observe(5, ready, press).started);
            assert_eq!(pointer.observe(6, ready, up).committed_x, Some(40.0));
        }
    }

    #[test]
    fn w52_seek_restore_rechecks_transport_and_exact_window_on_commit() {
        let slide = RailRange::from_readback(2.0, 10.0);
        let playing = SeekWindow::new(ButtonIntent::Pause, 10.0, slide);
        let ended = SeekWindow::new(ButtonIntent::Replay, 10.0, slide);
        let shortened = SeekWindow::new(ButtonIntent::Pause, 10.0, RailRange::from_readback(2.0, 9.0));
        let resumed = SeekWindow::new(ButtonIntent::Pause, 10.0, RailRange::from_readback(3.0, 10.0));
        assert_eq!(playing, resumed, "ordinary PTS changes do not revoke a gesture");
        let intent = ButtonIntent::SkipForward;
        let old = ButtonView { seek_window: Some(playing), ..button_view(7, 3, 6.0, 8, intent) };
        let new = ButtonView { seek_window: Some(ended), ..old };
        let focus = Some(Id::new("skip-forward"));
        let mut button = ButtonGesture::default();
        button.observe(1, Some(old), mouse_button(false, false), (false, false), focus, focus);
        button.observe(2, Some(old), mouse_button(true, true), (false, true), focus, focus);
        assert!(!button.continues(3, Some(new)), "controller confirmation also needs the previous window");
        assert_eq!(button.observe(3, Some(new), mouse_button(false, false), (true, false), focus, focus), None);
        assert!(button.continues(4, Some(new)));
        button.observe(4, Some(new), mouse_button(true, true), (false, true), focus, focus);
        assert_eq!(button.observe(5, Some(new), mouse_button(false, false), (true, false), focus, focus), Some(intent));

        let seen = Some(old.proof);
        for action in [PlaybackAction::Seek(2.0), PlaybackAction::Button(intent),
            PlaybackAction::Button(ButtonIntent::Play), PlaybackAction::Button(ButtonIntent::Pause)] {
            assert!(action.receipt_current(seen, seen, playing, Some(resumed)));
            assert!(!action.receipt_current(seen, seen, playing, Some(ended)));
            assert!(!action.receipt_current(seen, seen, playing, Some(shortened)));
            assert!(!action.receipt_current(seen, None, playing, Some(playing)));
        }
        let replay = PlaybackAction::Button(ButtonIntent::Replay);
        assert!(replay.receipt_current(seen, seen, ended, Some(ended)));
        assert!(!replay.receipt_current(seen, seen, ended, Some(playing)));
        assert!(slide.unwrap().seek_request(2.0, video::Status::Ended).unwrap().pause_before_seek);
        assert!(PlaybackAction::Volume(0.5).receipt_current(seen, seen, playing, None));
    }

    #[test]
    fn w52_seek_restore_after_recheck_is_focus_only_and_yields_to_user_navigation() {
        let seek = Id::new("seek");
        let volume = Id::new("volume");
        let back = Id::new("back");
        let gone = [(seek, false), (volume, false)];
        let ready = [(seek, true), (volume, true)];
        for origin in [seek, volume] {
            let mut focus = RailFocusRecovery::default();
            assert_eq!(focus.observe(Some(origin), back, gone, true, true, false), None);
            assert_eq!(focus.observe(Some(back), back, ready, false, true, false), None, "drain the old contact");
            assert_eq!(focus.observe(Some(back), back, ready, false, false, false), Some(origin));
            assert_eq!(focus.observe(Some(back), back, ready, false, false, false), None, "restore only once");
        }
        for (current, visibility, navigated) in [
            (Some(back), ready, true),
            (Some(volume), ready, false),
            (Some(back), [(seek, false), (volume, true)], false),
            (Some(Id::new("different session")), ready, false),
        ] {
            let mut focus = RailFocusRecovery::default();
            assert_eq!(focus.observe(Some(seek), back, gone, true, false, false), None);
            assert_eq!(focus.observe(current, back, visibility, false, false, navigated), None);
            assert_eq!(focus.observe(Some(back), back, ready, false, false, false), None);
        }
    }

    #[test]
    fn w53_m44w_ordinary_first_picture_confirm_keeps_visible_back() {
        use crate::bigpicture::focus::Focus;

        for (scale, width) in [(1.0, 768.0), (1.42, 620.0), (1.5, 480.0)] {
            // First-picture A closes; no A chooses transport and a later
            // directional return to stable Back works; a retired ticket
            // cannot claim the first-picture A or replay it on a later pass.
            for (confirm_first, valid_ticket) in [(true, true), (false, true), (true, false)] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut focus = Focus::default();
                let mut gallery = Gallery::default();
                let mut back_pointer = TimelinePointer::default();
                let ticket = if valid_ticket { 91_u64 } else { 0 };
                let origin = Id::new("ordinary-player-opener");
                let transport = Id::new(("managed-clip", 91_u64, 0_usize));
                let back = Id::new(("managed-clip", 91_u64, 3_usize));
                let rails = [Id::new("seek"), Id::new("volume")];
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 432.0));
                let picture = ctx.load_texture("synthetic verified frame",
                    egui::ColorImage::filled([2, 2], Color32::GREEN), Default::default());
                let mut prefer = true;
                let mut closed = false;

                for step in 0..4 {
                    let mut input = egui::RawInput {
                        focused: true, screen_rect: Some(screen), ..Default::default()
                    };
                    let has_picture = step > 0;
                    let press = (step == 1 && confirm_first) || step == 3;
                    if press || step == 2 && confirm_first {
                        input.events.push(egui::Event::Key {
                            key: egui::Key::Enter, physical_key: None, pressed: press,
                            repeat: false, modifiers: Default::default(),
                        });
                    }
                    let mut transport_activated = false;
                    let mut painted = false;
                    let mut out = ctx.run_ui(input, |ui| {
                        if closed { return; }
                        let Some(layout) = PlayerLayout::new(screen, ui.clip_rect(), scale, false)
                            else { return; };
                        painted = true;
                        let clip = screen.intersect(ui.clip_rect());
                        let top = layout.ordinary_buttons_top();
                        let back_rect = layout.button_rect(top, 5, 4, 2.0 * scale);
                        let (busy, pointer_live, _) = playback_pointer(ui, back_rect, clip);
                        let dir = (step == 2 && !confirm_first).then_some(Dir::Right);
                        focus.begin(ui, dir, ui.input(|i| i.key_pressed(egui::Key::Enter)));
                        if has_picture {
                            ui.painter().image(picture.id(), layout.stage,
                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                            if prefer {
                                let ready = !focus.moved && !busy && pointer_live
                                    && !ui.ctx().will_discard() && ticket != 0
                                    && media_d01_visible(ui, back_rect, clip);
                                prefer_ordinary_transport(&mut focus, transport, back, rails, ready);
                                prefer = false;
                            }
                            let rect = layout.button_rect(top, 5, 0, 2.0 * scale);
                            transport_activated = focus.item(ui, transport, rect, clip, Place::Page).activated;
                        }
                        let active = media_d01_visible(ui, back_rect, clip);
                        let focused_press = focus.controller_press_on(back);
                        let hit = shelf_hit(active, || focus.item(ui, back, back_rect, clip, Place::Page));
                        let controller = focused_press && hit.activated && !busy
                            && !hit.response.as_ref().is_some_and(|r| r.clicked());
                        let eligible = active && !focus.moved && pointer_live;
                        let action = player_back_action(&mut back_pointer, ui, back_rect, clip,
                            scale, ticket, false, eligible, controller, hit.response.as_ref())
                            .then_some(PlaybackAction::Back);
                        if player_exit(action, None) == Some(PlayerExit::Back) {
                            restore_player_origin(&mut gallery, &mut focus, origin);
                            closed = true;
                        } else {
                            focus.end(&[if has_picture { transport } else { back }], back);
                        }
                    });
                    textures.finish(&mut out);

                    let returns = valid_ticket && ((confirm_first && step >= 1) || step == 3);
                    assert_eq!(closed, returns, "scale={scale} ticket={ticket} first={confirm_first} step={step}");
                    assert_eq!(gallery.pending_focus, returns.then_some(origin));
                    assert_eq!(painted, !returns || step == if confirm_first { 1 } else { 3 });
                    let expected_focus = if returns { origin }
                        else if step == 0 || (!confirm_first && step >= 2) { back }
                        else { transport };
                    assert_eq!(focus.current, Some(expected_focus));
                    if valid_ticket || step == 2 {
                        assert!(!transport_activated, "Back/no input may not activate transport");
                    }
                }
            }
        }
    }

    #[test]
    fn w53_media_transport_focus_returns_only_after_same_session_fresh_frame() {
        use crate::bigpicture::focus::Focus;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(768.0, 432.0));
        let old = FrameProof { ticket: 23, decode_epoch: 7, verified: Version(1, 0, 0, 0, 0) };
        let current = FrameProof { decode_epoch: 8, ..old };
        let other = FrameProof { ticket: 24, ..current };

        for (selection, scale) in [(false, 1.0), (true, 1.5)] {
            for intent in [ButtonIntent::Pause, ButtonIntent::Replay, ButtonIntent::SkipBack, ButtonIntent::SkipForward] {
                let action = PlaybackAction::Button(intent);
                let slot = transport_successor_slot(action, selection).unwrap();
                let target = Id::new(("managed-clip", old.ticket, slot));
                let back = Id::new(("managed-clip", old.ticket, 3_usize));
                for cancel in [None, Some("direction"), Some("pointer Back"), Some("cancel"),
                    Some("old frame"), Some("wrong ticket"), Some("clipped")] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let mut focus = Focus::default();
                    let mut recovery = TransportFocusRecovery::default();
                    focus.current = Some(target);
                    let mut prior_texture = Some(ctx.load_texture("old transport proof",
                        egui::ColorImage::filled([2, 2], Color32::RED), Default::default()));
                    let prior_id = prior_texture.as_ref().unwrap().id();

                    for step in 0..5 {
                        // The first two committed gap passes have no picture. A
                        // successor can arrive only on step three of this fixture.
                        let (live, painted) = match step {
                            0 => (Some(old), Some(old)),
                            1 | 2 => (Some(current), None),
                            3 if cancel == Some("old frame") => (Some(current), Some(old)),
                            3 if cancel == Some("wrong ticket") => (Some(other), Some(other)),
                            _ => (Some(current), Some(current)),
                        };
                        if step == 1 { drop(prior_texture.take()); }
                        let dir = (step == 2 && cancel == Some("direction")).then_some(Dir::Left);
                        let press = step == 3 && cancel.is_none();
                        let mut activated = false;
                        let mut out = ctx.run_ui(egui::RawInput {
                            focused: true, screen_rect: Some(screen), ..Default::default()
                        }, |ui| {
                            let Some(layout) = PlayerLayout::new(screen, ui.clip_rect(), scale, selection)
                                else { return; };
                            let top = layout.ordinary_buttons_top();
                            let target_index = if slot == 0 || slot == 9 { 0 } else { slot };
                            let rect = layout.button_rect(top, 5, target_index, 2.0 * scale);
                            let back_rect = layout.button_rect(top, 5, 4, 2.0 * scale);
                            let clip = ui.clip_rect();
                            focus.begin(ui, dir, press);
                            let abandon = transport_focus_abandoned(&focus, back,
                                step == 2 && cancel == Some("pointer Back"),
                                !(step == 2 && cancel == Some("cancel")));
                            if let Some(texture) = prior_texture.as_ref() {
                                ui.painter().image(texture.id(), layout.stage,
                                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                            }
                            recovery.observe(&mut focus, back, live, painted, abandon, false,
                                |id| id == target && cancel != Some("clipped") && media_d01_visible(ui, rect, clip));
                            if painted == live && painted.is_some() {
                                activated |= focus.item(ui, target, rect, clip, Place::Page).activated;
                            }
                            activated |= focus.item(ui, back, back_rect, clip, Place::Page).activated;
                            focus.end(&[back], back);
                        });
                        textures.finish(&mut out);
                        assert!(!activated, "{intent:?} {selection} {cancel:?}, pass {step}");
                        if step == 0 {
                            assert!(textures.image(prior_id).is_some());
                            assert_eq!(focus.current, Some(target));
                            recovery.arm(target, old, Some(current.decode_epoch));
                        } else {
                            assert!(textures.image(prior_id).is_none(), "the old picture must not remain resident");
                            let expected = if step >= 3 && cancel.is_none() { target } else { back };
                            assert_eq!(focus.current, Some(expected), "{intent:?} {selection} {cancel:?}, pass {step}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w52_seek_restore_real_rail_rejects_old_confirm_before_new_eof_edit() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 240.0));
        let rail = Rect::from_min_size(pos2(30.0, 120.0), vec2(220.0, 46.0));
        let axis = compute_sp_slider_geometry(rail_art(rail), 0.0, 1.0).track;
        let id = Id::new("ordinary-seek");
        let mut focus = crate::bigpicture::focus::Focus::default();
        focus.current = Some(id);
        let mut draft = None;
        let mut pointer = TimelinePointer::default();
        let seen = Some(FrameProof { ticket: 11, decode_epoch: 3, verified: Version(1, 2, 3, 4, 5) });
        let mut paint = |transport, position, press| {
            let timeline = RailRange::from_readback(position, 10.0);
            let window = SeekWindow::new(transport, 10.0, timeline);
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, press);
                let (_, _, command) = edit_rail(&mut draft, &mut pointer, &mut focus,
                    ui, id, rail, axis, screen, 1.0, seen, timeline, Some(window), press);
                action = command;
                focus.end(&[id], id);
            });
            textures.finish(&mut out);
            (action, draft.map(|draft| draft.target))
        };
        assert_eq!(paint(ButtonIntent::Pause, 2.0, false), (None, None));
        assert_eq!(paint(ButtonIntent::Pause, 2.0, true), (None, Some(2.0)));
        assert_eq!(paint(ButtonIntent::Replay, 10.0, true), (None, None), "stale A cannot seek or arm");
        assert_eq!(paint(ButtonIntent::Replay, 10.0, true), (None, Some(10.0)));
        assert_eq!(paint(ButtonIntent::Replay, 10.0, true), (Some(10.0), None), "fresh A can position without replay");
    }


    #[test]
    fn w53_same_length_a_b_a_retired_repeat_never_arms_or_seeks_new_playback() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 300.0));
        let rail = Rect::from_min_size(pos2(30.0, 100.0), vec2(260.0, 46.0));
        let axis = Rect::from_min_max(pos2(40.0, 120.0), pos2(280.0, 132.0));
        let target = pos2(axis.center().x, rail.center().y);
        let a=FrameProof{ticket:71,decode_epoch:3,verified:Version(1,2,3,4,5)};
        // Every opening has a separate native ticket, even identical name,
        // duration, epoch, and index version. The same A reopening is A2.
        let b=FrameProof{ticket:72,..a};
        let a2=FrameProof{ticket:73,..a};
        let mut focus=crate::bigpicture::focus::Focus::default();
        let mut pointer=TimelinePointer::default();
        let mut draft=None;
        let key_repeat = || egui::Event::Key { key: egui::Key::Enter, physical_key: None,
            pressed: true, repeat: true, modifiers: Default::default() };
        let button = |pressed| egui::Event::PointerButton { pos:target, button:egui::PointerButton::Primary,
            pressed,modifiers:Default::default() };
        let mut paint=|current:FrameProof, shown:Option<FrameProof>, root_fresh:bool, press:bool, events:Vec<egui::Event>| {
            let present=shown.filter(|p| p.ticket==current.ticket && p.decode_epoch==current.decode_epoch);
            let timeline=RailRange::from_readback(2.0,8.0);
            let window=SeekWindow::new(ButtonIntent::Play,8.0,timeline);
            let id=Id::new(("managed-clip",current.ticket,7usize));
            focus.current=Some(id);
            let mut command=None;
            let mut out=ctx.run_ui(egui::RawInput {focused:true,screen_rect:Some(screen),events,..Default::default()},|ui| {
                focus.begin(ui,None,press);
                let fresh=player_fresh_controller(ui,root_fresh);
                (_,_,command)=edit_rail(&mut draft,&mut pointer,&mut focus,ui,id,rail,axis,screen,1.0,
                    present,timeline,Some(window),fresh);
                focus.end(&[id],id);
            });
            textures.finish(&mut out);
            (command,draft.map(|d|d.view.proof))
        };
        assert_eq!(paint(a,Some(a),false,false,vec![]),(None,None));
        assert_eq!(paint(a,Some(a),true,true,vec![]),(None,Some(a)));
        assert_eq!(paint(b,Some(a),false,true,vec![key_repeat()]),(None,None));
        assert_eq!(paint(b,Some(b),false,false,vec![]),(None,None));
        assert_eq!(paint(b,Some(b),false,true,vec![key_repeat()]),(None,None),"old repeated Enter cannot arm a new clip");
        assert_eq!(paint(b,Some(b),false,true,vec![key_repeat()]),(None,None));
        // Closing B wins a simultaneous stale decoder failure; its late
        // frame and A's previous same-name frame cannot authorize A2.
        assert_eq!(player_exit(Some(PlaybackAction::Back),Some(PlaybackNotice::DecodeFailed)),Some(PlayerExit::Back));
        assert_eq!(paint(a2,Some(b),false,true,vec![key_repeat()]),(None,None));
        assert_eq!(paint(a2,Some(a),false,false,vec![]),(None,None));
        assert_eq!(paint(a2,Some(a2),false,false,vec![]),(None,None));
        assert_eq!(paint(a2,Some(a2),false,true,vec![]),(None,None),"synthetic Focus hint cannot arm");
        assert_eq!(paint(a2,Some(a2),true,true,vec![]),(None,Some(a2)));
        assert_eq!(paint(a2,Some(a2),false,true,vec![key_repeat()]),(None,Some(a2)),"repeat cannot commit a valid draft");
        assert_eq!(paint(a2,Some(a2),true,true,vec![]),(Some(2.0),None));
        // A2 may seek by a deliberate pointer contact independent of raw A.
        assert_eq!(paint(a2,Some(a2),false,false,vec![egui::Event::PointerMoved(target),button(true)]).1,Some(a2));
        assert_eq!(paint(a2,Some(a2),false,false,vec![button(false)]).0,Some(4.0));
        let fresh=synthetic_local_frame(a2.ticket,a2.decode_epoch,8,2.0);
        let mut retired=ProofRetirement::new(ProofTransport::Paused,2.0,Some(2)).unwrap();
        retired.seek_issued=true;
        assert!(!retired.accepts(a2.ticket,&synthetic_local_frame(a.ticket,3,8,2.0)));
        assert!(!retired.accepts(a2.ticket,&synthetic_local_frame(b.ticket,3,8,2.0)));
        assert!(retired.accepts(a2.ticket,&fresh));
    }

    #[test]
    fn w52_seek_rail_switch_rejects_long_clip_draft_then_stays_inside_short_clip() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 240.0));
        let rail = Rect::from_min_size(pos2(30.0, 120.0), vec2(220.0, 46.0));
        let axis = compute_sp_slider_geometry(rail_art(rail), 0.0, 1.0).track;
        let id = Id::new("seek-after-clip-switch");
        let mut focus = crate::bigpicture::focus::Focus::default();
        focus.current = Some(id);
        let mut draft = None;
        let mut pointer = TimelinePointer::default();
        let mut paint = |proof, position, duration, press, dir| {
            let timeline = RailRange::from_readback(position, duration);
            let window = SeekWindow::new(ButtonIntent::Play, duration, timeline);
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                focus.begin(ui, dir, press);
                let (_, _, command) = edit_rail(&mut draft, &mut pointer, &mut focus,
                    ui, id, rail, axis, screen, 1.0, Some(proof), timeline, Some(window), press);
                action = command;
                focus.end(&[id], id);
            });
            textures.finish(&mut out);
            (action, draft.map(|draft| draft.target))
        };
        let long = FrameProof { ticket: 11, decode_epoch: 3, verified: Version(1, 2, 3, 4, 5) };
        let short = FrameProof { ticket: 12, decode_epoch: 3, verified: Version(1, 2, 3, 4, 6) };
        assert_eq!(paint(long, 9.9, 10.0, false, None), (None, None));
        assert_eq!(paint(long, 9.9, 10.0, true, None), (None, Some(9.9)));
        assert_eq!(paint(short, 0.0, 0.431, true, None), (None, None));
        assert_eq!(paint(short, 0.0, 0.431, true, None), (None, Some(0.0)));
        assert_eq!(paint(short, 0.0, 0.431, false, Some(Dir::Left)), (None, Some(0.0)));
        for _ in 0..48 {
            let (action, requested) = paint(short, 0.0, 0.431, false, Some(Dir::Right));
            assert_eq!(action, None);
            assert!((0.0..=0.431).contains(&requested.unwrap()));
        }
        assert_eq!(paint(short, 0.0, 0.431, true, None), (Some(0.431), None));
        let current = RailRange::from_readback(0.0, 0.431).unwrap();
        assert_eq!(current.seek_position(-5.0), 0.0);
        assert_eq!(current.seek_position(current.pointer_target(axis, axis.right() + 30.0).unwrap()),
            current.seek_position(current.duration));
        assert_eq!((current.seek_position(current.duration) * 1e6).round() as u64, 430_999);
    }

    // Exercise the installed hit path, not a synthetic PlaybackAction::Back.
    // A poll failure is injected on the physical release frame: no video,
    // decoder, application, account or persistent state is required.
    #[test]
    fn m42b_current_back_release_wins_late_failure_but_replaced_ticket_cannot_cancel_it() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 400.0));
        for (selection, scale) in [(false, 1.0), (true, 1.5)] {
            for successor in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let layout = PlayerLayout::new(screen, screen, scale, selection).unwrap();
                let rect = layout.button_rect(layout.ordinary_buttons_top(), 5, 4, 2.0 * scale);
                let at = rect.center();
                let mut receipt = TimelinePointer::default();
                let button = |pressed| egui::Event::PointerButton {
                    pos: at, button: egui::PointerButton::Primary, pressed,
                    modifiers: Default::default(),
                };
                let failure = Some(PlaybackNotice::DecodeFailed);
                let mut paint = |ticket, events, error| {
                    let id = Id::new(("managed-clip", ticket, 3usize));
                    let mut exit = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        focused: true, screen_rect: Some(screen), events, ..Default::default()
                    }, |ui| {
                        let response = ui.interact(rect, id, egui::Sense::click());
                        let back = player_back_action(&mut receipt, ui, rect, screen, scale,
                            ticket, selection, media_d01_visible(ui, rect, screen),
                            false, Some(&response));
                        exit = player_exit(back.then_some(PlaybackAction::Back), error);
                    });
                    textures.finish(&mut out);
                    exit
                };
                assert_eq!(paint(21, vec![], None), None);
                assert_eq!(paint(21, vec![egui::Event::PointerMoved(at), button(true)], None), None);
                let (ticket, expected) = if successor {
                    (22, PlayerExit::DecoderFailure(PlaybackNotice::DecodeFailed))
                } else {
                    (21, PlayerExit::Back)
                };
                assert_eq!(paint(ticket, vec![button(false)], failure), Some(expected));
                assert_eq!(paint(ticket, vec![], None), None, "old release must not replay");
                assert_eq!(paint(ticket, vec![button(true)], None), None);
                assert_eq!(paint(ticket, vec![button(false)], None), Some(PlayerExit::Back));
            }
        }
    }

    #[test]
    fn m42b_restarted_clip_rail_rejects_prior_pointer_and_keeps_current_cursor() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 300.0));
        let rail = Rect::from_min_size(pos2(30.0, 100.0), vec2(260.0, 46.0));
        let axis = compute_sp_slider_geometry(rail_art(rail), 0.0, 1.0).track;
        let target = pos2(axis.center().x, rail.center().y);
        let old = FrameProof { ticket: 71, decode_epoch: 3, verified: Version(1, 2, 3, 4, 5) };
        // Reopening the same displayed name can repeat duration, decode epoch,
        // publication version and coordinates. The playback ticket cannot repeat.
        let new = FrameProof { ticket: 72, ..old };
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut pointer = TimelinePointer::default();
        let mut draft = None;
        let button = |pressed| egui::Event::PointerButton {
            pos: target, button: egui::PointerButton::Primary, pressed,
            modifiers: Default::default(),
        };
        let mut paint = |ticket: u64, proof: Option<FrameProof>, position: f64, events| {
            let id = Id::new(("managed-clip", ticket, 7usize));
            let timeline = RailRange::from_readback(position, 8.0).unwrap();
            let presentation = proof.filter(|proof| proof.ticket == ticket);
            let window = SeekWindow::new(ButtonIntent::Play, 8.0, Some(timeline));
            let mut seek = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                (_, _, seek) = edit_rail(&mut draft, &mut pointer, &mut focus, ui, id,
                    rail, axis, screen, 1.0, presentation, Some(timeline), Some(window), false);
                draw_seek_rail(ui.painter(), rail, rail, 1.0, "", presentation.map(|_| timeline),
                    draft, false, Color32::WHITE);
                focus.end(&[id], id);
            });
            textures.finish(&mut out);
            (seek, draft.map(|value| value.view.proof), out.shapes)
        };
        assert_eq!(paint(71, Some(old), 2.0, vec![]).0, None);
        let (_, active, _) = paint(71, Some(old), 2.0,
            vec![egui::Event::PointerMoved(target), button(true)]);
        assert_eq!(active, Some(old));
        assert_eq!(paint(72, Some(old), 2.0, vec![button(false)]).0, None);
        let (seek, active, shapes) = paint(72, Some(new), 0.0, vec![]);
        assert_eq!((seek, active), (None, None));
        let new_cursor = compute_sp_slider_geometry(rail_art(rail), 0.0, 1.0).handle_center;
        assert!(shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Circle(circle)
            if circle.center == new_cursor && circle.fill != Color32::TRANSPARENT)));
        let (seek, active, _) = paint(72, Some(new), 0.0, vec![button(true)]);
        assert_eq!((seek, active), (None, Some(new)));
        assert_eq!(paint(72, Some(new), 0.0, vec![button(false)]).0,
            RailRange::from_readback(0.0, 8.0).unwrap().pointer_target(axis, target.x));
        assert_eq!(paint(72, Some(new), 0.0, vec![]).0, None);
    }

    #[test]
    fn w52_seek_restore_back_requires_original_asset_anchor_and_visit() {
        let scope = (7, 11, PathBuf::from("synthetic"));
        let path = scope.2.join("clip-a");
        let stamp = FileStamp(1, 2, 3, 4, 5, (6, 7));
        let anchor = MediaAssetReturn {
            policy: super::super::MediaAssetReturnPolicy::NearestDistinct,
            scope: scope.clone(), login: 13, visit: 17, path: path.clone(), stamp,
            index: 3, offset: 50.0, anchor_fraction: Some(0.25),
        };
        assert!(matching_player_return(&anchor, &scope, 13, 17, &path, stamp));
        assert!(!matching_player_return(&anchor, &scope, 14, 17, &path, stamp));
        assert!(!matching_player_return(&anchor, &scope, 13, 18, &path, stamp));
        assert!(!matching_player_return(&anchor, &scope, 13, 17, &scope.2.join("clip-b"), stamp));
        assert!(!matching_player_return(&anchor, &scope, 13, 17, &path, FileStamp(1, 3, 3, 4, 5, (6, 7))));
        assert!(!matching_player_return(&anchor, &(8, 11, scope.2.clone()), 13, 17, &path, stamp));
        assert!(!matching_player_return(&anchor, &(7, 12, scope.2.clone()), 13, 17, &path, stamp));
    }

    #[test]
    fn w49_player_raw_focus_loss_retires_even_with_stale_viewport_summary() {
        assert!(playback_focus_live(true, Some(true), Some(false), false));
        assert!(playback_focus_live(true, None, None, false));
        assert!(!playback_focus_live(false, Some(true), Some(false), false));
        assert!(!playback_focus_live(true, Some(true), Some(false), true));
        assert!(!playback_focus_live(true, None, None, true));
        assert!(!playback_focus_live(true, Some(false), Some(false), false));
        assert!(!playback_focus_live(true, Some(true), Some(true), false));
    }

    #[test]
    fn w52_narrow_rail_keeps_long_seek_target_before_hint_or_readback() {
        let shown = "01:15:59.900 / 02:59:59.999";
        let target = playback_readback_ms(7_201.125, 10_799.999);
        assert_eq!(target, "02:00:01.125");
        let label = |width, input| rail_draft_label(shown, target.clone(), input,
            |text| text.chars().count() <= width);
        assert!(label(80, RailInput::Keys).starts_with(shown));
        assert_eq!(label(28, RailInput::Keys), "→ 02:00:01.125  ← → · A");
        assert_eq!(label(15, RailInput::Keys), "→ 02:00:01.125");
        assert_eq!(label(12, RailInput::Pointer), target);
        assert_eq!(rail_draft_label("Volume 80%", "15%".into(), RailInput::Pointer,
            |s| s.chars().count() <= 5), "→ 15%");
    }

    #[test]
    fn w52_ordinary_volume_uses_measured_width_at_150_percent() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let scale = 1.50;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 240.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let layout = PlayerLayout::new(screen, screen, scale, false).unwrap();
            let rails = Rect::from_min_max(pos2(screen.left(), layout.stage.bottom()),
                pos2(screen.right(), layout.ordinary_buttons_top())).shrink2(vec2(10.0 * scale, 2.0 * scale));
            let split = rails.left() + rails.width() * 0.72;
            let gutter = (12.0 * scale).min(rails.width() * 0.05);
            let volume_rail = Rect::from_min_max(pos2(split + gutter, rails.top()), rails.max);
            let p = ui.painter().with_clip_rect(screen);
            let fits = |text: &str| rail_label_fits(&p, volume_rail, scale, text);
            let label = "Громкость";
            assert!(fits("100%"));
            assert!(!fits("Громкость 100%"));
            assert_eq!(ordinary_volume_label(label, 1.0, None, fits), "100%");
            assert!(!fits("Громкость 0%"));
            assert_eq!(ordinary_volume_label(label, 0.0, None, fits), "0%");

            let probe = Rect::from_min_size(screen.min, vec2(360.0, volume_rail.height()));
            let font = rail_label_font(rail_label_rect(probe), scale);
            let width = |s: &str| paint::text_width(&p, s, font.clone());
            let with_width = |w| Rect::from_min_size(probe.min, vec2(w, probe.height()));
            let fits_at = |w, s: &str| rail_label_fits(&p, with_width(w), scale, s);

            let wide = width("Громкость 100%") + 1.0;
            assert_eq!(ordinary_volume_label(label, 1.0, None, |s| fits_at(wide, s)), "Громкость 100%");
            assert_eq!(ordinary_volume_label(label, 1.0, None, |s| fits_at(width("100%") - 1.0, s)), "");
            let reason = "Indisponible";
            let reason_only = width(reason) + 1.0;
            assert!(!fits_at(reason_only, "Volume · Indisponible"));
            assert_eq!(rail_value_label("Volume", " · ", reason, |s| fits_at(reason_only, s)), reason);
            let both = width("Volume · Indisponible") + 1.0;
            assert_eq!(rail_value_label("Volume", " · ", reason, |s| fits_at(both, s)),
                "Volume · Indisponible");

            // The localized reason was wider than the real 28% rail. It now
            // fits on a wider text-only span alongside a whole PTS label.
            let seek_rail = Rect::from_min_max(rails.min, pos2(split - gutter, rails.bottom()));
            let time = RailRange::from_presented(7201.125, 10799.999, None);
            let (seek_label, status_label) =
                unavailable_rail_labels(&p, seek_rail, volume_rail, scale, reason, time, false);
            assert!(!fits(reason));
            assert!(status_label.left() < volume_rail.left());
            assert!(seek_label.right() < status_label.left());
            assert_eq!(rail_value_label("Volume", " · ", reason,
                |s| rail_label_fits(&p, status_label, scale, s)), reason);
            let time = time.unwrap();
            assert!(!ordinary_time_label(time, None, |s| rail_label_fits(&p, seek_label, scale, s)).is_empty());
            assert_eq!(unavailable_rail_labels(&p, seek_rail, volume_rail, scale,
                reason, Some(time), true), (seek_rail, volume_rail));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_ordinary_long_time_keeps_both_ends_before_falling_back_to_current_pts() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let scale = 1.50;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 220.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(screen);
            let timeline = RailRange::from_presented(7201.125, 10799.999, None).unwrap();
            let rail = |w| Rect::from_min_size(screen.min, vec2(w, 48.0));
            let font = rail_label_font(rail_label_rect(rail(screen.width())), scale);
            let width = |s: &str| paint::text_width(&p, s, font.clone());
            let fits_at = |w, s: &str| rail_label_fits(&p, rail(w), scale, s);
            let full = "02:00:01.125 / 02:59:59.999";
            let compact = "02:00:01 / 02:59:59";
            let current = "02:00:01.125";
            let whole = "02:00:01";
            let measured = [full, compact, current, whole].map(|s| width(s) + 1.0);
            assert!(measured.windows(2).all(|pair| pair[0] > pair[1] + 1.0));
            for (expected, limit) in [full, compact, current, whole].into_iter().zip(measured) {
                assert_eq!(ordinary_time_label(timeline, None, |s| fits_at(limit, s)), expected);
            }
            assert_eq!(ordinary_time_label(timeline, None, |s| fits_at(width(whole) - 1.0, s)), "");

            let tiny = RailRange::from_presented(0.125, 0.500, None).unwrap();
            let cap = width("00:00.125") + 1.0;
            assert_eq!(ordinary_time_label(tiny, None, |s| fits_at(cap, s)), "00:00.125");
            assert_eq!(timeline.position, 7201.125);
            assert_eq!(timeline.duration, 10799.999);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w50_player_footer_and_timeline_use_actual_clipped_view_at_scaled_dpr() {
        for scale in [1.42_f32, 1.50] {
            let area = Rect::from_min_max(pos2(12.0,55.0),
                pos2(1920.0/scale-12.0,1080.0/scale-20.0));
            let clip = Rect::from_min_max(area.min, pos2(area.right(), area.bottom()-60.0));
            for selection in [false,true] {
                let layout = PlayerLayout::new(area,clip,scale,selection).unwrap();
                assert_eq!(layout.area, clip);
                assert!(clip.contains_rect(layout.stage));
                let (top,count,inset) = (layout.ordinary_buttons_top(),5,2.0*scale);
                let mut previous = None;
                for i in 0..count {
                    let button = layout.button_rect(top,count,i,inset);
                    assert!(button.is_positive() && clip.contains_rect(button));
                    assert!(button.height() >= 44.0);
                    assert!(button.top() >= layout.stage.bottom());
                    if let Some(prev) = previous { assert!(button.left() > prev); }
                    previous = Some(button.right());
                }
                let rails = Rect::from_min_max(pos2(layout.area.left(),layout.stage.bottom()),
                    pos2(layout.area.right(),top)).shrink2(vec2(10.0*scale,2.0*scale));
                let split=rails.left()+rails.width()*0.72;
                let gap=(12.0*scale).min(rails.width()*0.05);
                let rail_rects = if selection { [Some(rails), None] } else {
                    [Some(Rect::from_min_max(rails.min,pos2(split-gap,rails.bottom()))),
                        Some(Rect::from_min_max(pos2(split+gap,rails.top()),rails.max))]
                };
                for rail in rail_rects.into_iter().flatten() {
                    assert!(clip.contains_rect(rail) && rail.is_positive());
                    let axis=compute_sp_slider_geometry(rail_art(rail),0.0,scale).track;
                    assert!(rail.contains_rect(axis) && axis.is_positive());
                    assert_eq!(timeline_fraction(axis,axis.left()),Some(0.0));
                    assert_eq!(timeline_fraction(axis,axis.right()),Some(1.0));
                }
            }
            assert!(PlayerLayout::new(area,Rect::NOTHING,scale,true).is_none());
        }
    }

    #[test]
    fn w50_player_readback_uses_one_corrected_time_without_changing_half_open_pts() {
        assert_eq!(playback_readback_ms(1.9999999999999,10.0),"00:02");
        assert_eq!(playback_readback_ms(3599.999999999999,4000.0),"01:00:00");
        assert_eq!(playback_readback_ms(1.9994,10.0),"00:01.999");
        assert_eq!(playback_readback_ms(0.125,0.5),"00:00.125");
        let range = ClipTrimRangeMs { start_ms: 1000, end_ms: 2000 };
        assert!(selection_frame_allowed(range,9,9,true,1.9999999999999));
        assert!(!selection_frame_allowed(range,9,9,true,2.0));
        assert!(selection_must_stop(range,9,2.0,false,Some((9,1.9999999999999)),true));
    }

    #[test]
    fn w27_selection_preview_is_half_open_and_requires_the_real_authorized_frame_ticket() {
        let range = ClipTrimRangeMs { start_ms: 3_000, end_ms: 8_000 };
        for pts in [3.0, 5.5, 7.999] {
            assert!(selection_frame_allowed(range, 9, 9, true, pts));
        }
        for pts in [f64::NAN, f64::INFINITY, 2.999, 8.0, 9.0] {
            assert!(!selection_frame_allowed(range, 9, 9, true, pts));
        }
        assert!(!selection_frame_allowed(range, 9, 8, true, 5.0));
        assert!(!selection_frame_allowed(range, 9, 9, false, 5.0));
        assert!(!selection_frame_allowed(range, 0, 0, true, 5.0));
        assert!(!selection_must_stop(range, 9, 3.0, false, None, false)); // loading
        assert!(!selection_must_stop(range, 9, 5.0, false, Some((9, 5.0)), true));
        assert!(selection_must_stop(range, 9, 8.0, false, Some((9, 7.99)), true));
        assert!(selection_must_stop(range, 9, 5.0, true, Some((9, 5.0)), true));
        assert!(selection_must_stop(range, 9, 3.0, false, Some((9, 2.99)), true));
        assert!(selection_must_stop(range, 9, 5.0, false, Some((8, 5.0)), true));
        assert!(selection_must_stop(range, 9, 5.0, false, Some((9, 5.0)), false));
    }

    #[test]
    fn m49s_short_successor_scrub_does_not_inherit_old_selection_tail() {
        // A and B can have the same nominal duration and presented timestamp.
        // Neither is proof that A's decoded endpoint or release belongs to B.
        let start = 1_000;
        let range = ClipTrimRangeMs { start_ms: start, end_ms: start + 1 };
        let first = FrameProof { ticket: 41, decode_epoch: 3, verified: Version(1, 2, 3, 4, 5) };
        let next = FrameProof { ticket: 42, verified: Version(1, 2, 3, 4, 6), ..first };
        let pts = 1.000_125;
        let eof = 1.000_250;
        let mut witness = None;
        assert_eq!(selection_step(range, first.ticket, eof, true,
            Some((first.ticket, pts)), true, true), SelectionStep::HoldEnd);
        let a = selection_readback(&mut witness, first.verified, range, pts, Some(eof)).unwrap();
        assert_eq!((a.position * 1e6).round() as u64, 125);
        assert_eq!((a.duration * 1e6).round() as u64, 250);
        let old_seek = PlaybackAction::Seek(a.duration);
        let old_window = SeekWindow::new(ButtonIntent::Replay, 0.001, Some(a));

        // Empty or still-loading successor: no time can be inferred from
        // its position, a late old picture, or an EOF with no picture.
        assert!(selection_timeline(ClipTrimRangeMs { start_ms: start, end_ms: start }, pts).is_none());
        assert_eq!(selection_step(range, next.ticket, eof, true, None, true, true),
            SelectionStep::Close);
        assert_eq!(selection_step(range, next.ticket, eof, true,
            Some((first.ticket, pts)), true, true), SelectionStep::Close);
        assert!(!old_seek.receipt_current(Some(first), None, old_window, None));

        let b = selection_readback(&mut witness, next.verified, range, pts, None).unwrap();
        let next_window = SeekWindow::new(ButtonIntent::Play, 0.001, Some(b));
        assert!(!old_seek.receipt_current(Some(first), Some(next), old_window, Some(next_window)));
        assert_eq!((b.position * 1e6).round() as u64, 125, "readback is the submitted picture");
        assert_eq!((b.duration * 1e6).round() as u64, 1_000, "old decoded tail survived clip switch");
        assert!(witness.is_none());
        let axis = Rect::from_min_max(pos2(20.0, 20.0), pos2(420.0, 50.0));
        let target = b.pointer_target(axis, axis.right()).unwrap();
        let edge = PlaybackAction::Seek(target);
        assert!(edge.receipt_current(Some(next), Some(next), next_window, Some(next_window)));
        let (position, replay) = selection_position_request(edge, ButtonIntent::Play, b).unwrap();
        assert!(!replay);
        assert_eq!((position * 1e6).round() as u64, 999, "last legal microsecond, not EOF");
        assert_eq!((b.position * 1e6).round() as u64, 125, "seek is not a decoded receipt");
    }

    #[test]
    fn m49s_selection_cancel_after_scrub_covers_old_picture_and_returns_to_opener() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 300.0));
        let area = Rect::from_min_size(pos2(20.0, 20.0), vec2(440.0, 230.0));
        let button = Rect::from_min_size(pos2(330.0, 190.0), vec2(100.0, 36.0));
        let back = Id::unique("empty successor Back to trim");
        let opener = Id::unique("selection preview opener");
        let root = Id::unique("neutral root focus");
        let mut gallery = Gallery::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut preferred = Some(back);
        let raw = || egui::RawInput {
            focused: true, screen_rect: Some(screen), ..Default::default()
        };
        let image = ctx.load_texture("synthetic selection predecessor",
            egui::ColorImage::filled([2, 2], Color32::BLUE), egui::TextureOptions::NEAREST);
        let texture = image.id();
        let mut out = ctx.run_ui(raw(), |ui| {
            ui.set_clip_rect(screen);
            ui.painter().image(texture, area, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE);
        });
        let rendered = textures.with_frame(&mut out, |resident, shapes| {
            resident.image(texture).is_some() && !shapes.shapes.is_empty()
        });
        assert!(rendered);
        drop(image);

        let mut out = ctx.run_ui(raw(), |ui| {
            ui.set_clip_rect(screen);
            focus.begin(ui, None, false);
            focus.current = Some(back);
            focus.item(ui, back, button, area, Place::Page);
            // The empty selection never offers an ordinary seek; independent
            // Back must still win when a terminal decoder receipt races it.
            let end = player_exit(Some(PlaybackAction::Back), Some(PlaybackNotice::DecodeFailed));
            if end == Some(PlayerExit::Back) {
                retire_player_surface(&mut focus, &mut preferred, ui.painter(), Some(area));
                restore_player_origin(&mut gallery, &mut focus, opener);
            }
            focus.end(&preferred.into_iter().collect::<Vec<_>>(), root);
        });
        let covered = out.shapes.last().is_some_and(|shape|
            shape.clip_rect == area && matches!(&shape.shape, egui::Shape::Rect(rect)
                if rect.rect == area && rect.fill == Color32::BLACK));
        textures.finish(&mut out);
        assert!(covered, "Back must cover the retired player and win a simultaneous failure");
        assert!(textures.image(texture).is_none(), "old picture no longer resident after return");
        assert!(!focus.exists(back));
        assert!(preferred.is_none());
        assert_eq!(focus.current, Some(opener));
        assert_eq!(gallery.pending_focus, Some(opener));
    }

    #[test]
    fn w52_short_selection_actual_eof_holds_only_current_picture_and_readback_stays_inside() {
        use SelectionStep::*;
        for (range, pts, end) in [
            (ClipTrimRangeMs{start_ms:17,end_ms:421}, 0.388,0.405),
            (ClipTrimRangeMs{start_ms:29_850,end_ms:30_000},29.950,29.973),
            (ClipTrimRangeMs{start_ms:29_999,end_ms:30_000},29.999,29.999_5),
        ] {
            let exclusive=range.end_ms as f64/1000.0;
            let step=|clock,ended,frame,authorized,played|
                selection_step(range,9,clock,ended,frame,authorized,played);
            assert_eq!(step(end,true,Some((9,pts)),true,true),HoldEnd);
            assert_eq!(step(exclusive,true,Some((9,pts)),true,true),HoldEnd);
            assert_eq!(step(exclusive,false,Some((9,pts)),true,true),Continue);
            assert_eq!(step(end,true,Some((8,pts)),true,true),Close);
            assert_eq!(step(end,true,Some((9,pts)),false,true),Close);
            assert_eq!(step(end,true,None,true,true),Close);
            assert_eq!(step(end,true,Some((9,pts)),true,false),Close);
            assert_eq!(step(end,true,Some((9,exclusive)),true,true),Close);
            assert_eq!(step(pts-0.000_001,true,Some((9,pts)),true,true),Close);
            assert_eq!(step(exclusive+0.000_001,true,Some((9,pts)),true,true),Close);
            assert_eq!(step(f64::NAN,true,Some((9,pts)),true,true),Close);
            assert!(selection_timeline(range, exclusive).is_none());
            assert!(selection_timeline(range, range.start_ms as f64 / 1000.0 - 0.000_001).is_none());
            let rail = selection_timeline(range, exclusive - 0.000_000_1).unwrap();
            assert_eq!((rail.position * 1e6).round() as u64, range.duration_ms() * 1000 - 1);
        }
    }

    #[test]
    fn w52_trim_preview_transport_uses_relative_picture_and_half_open_targets() {
        let axis = Rect::from_min_max(pos2(10.0, 0.0), pos2(110.0, 20.0));
        for (start, end) in [(17, 421), (29_850, 30_000), (29_999, 30_000), (3_000, 15_000)] {
            let range = ClipTrimRangeMs { start_ms: start, end_ms: end };
            let start_us = start * 1000;
            let end_us = end * 1000;
            let as_us = |seconds: f64| (seconds * 1e6).round() as u64;
            let at = |us: u64| us as f64 / 1e6;
            let middle = start_us + (end_us - start_us) / 2;
            let rail = selection_timeline(range, at(middle)).unwrap();
            assert_eq!(as_us(rail.position), middle - start_us);
            assert_eq!(as_us(rail.duration), end_us - start_us);
            assert_eq!(as_us(selection_seek_target(range, rail.pointer_target(axis, axis.center().x).unwrap()).unwrap()), middle);
            for (x, expected) in [(axis.left(), start_us), (axis.right(), end_us - 1)] {
                let target = rail.pointer_target(axis, x).unwrap();
                let seek = selection_position_request(PlaybackAction::Seek(target), ButtonIntent::Replay, rail).unwrap();
                assert!(!seek.1, "a touch seek from EOF positions without replay");
                assert_eq!(as_us(selection_seek_target(range, seek.0).unwrap()), expected);
            }
            let skip = |intent, phase| selection_position_request(PlaybackAction::Button(intent), phase, rail).unwrap();
            let (back, resume) = skip(ButtonIntent::SkipBack, ButtonIntent::Pause);
            assert!(resume);
            assert_eq!(as_us(selection_seek_target(range, back).unwrap()), middle.saturating_sub(5_000_000).max(start_us));
            let (forward, resume) = skip(ButtonIntent::SkipForward, ButtonIntent::Play);
            assert!(!resume);
            assert_eq!(as_us(selection_seek_target(range, forward).unwrap()), (middle + 5_000_000).min(end_us - 1));
            let (pause, resume) = skip(ButtonIntent::Pause, ButtonIntent::Pause);
            assert!(!resume);
            assert_eq!(as_us(selection_seek_target(range, pause).unwrap()), middle);
            let (replay, resume) = skip(ButtonIntent::Replay, ButtonIntent::Replay);
            assert!(resume);
            assert_eq!(as_us(selection_seek_target(range, replay).unwrap()), start_us);
            assert!(selection_position_request(PlaybackAction::Button(ButtonIntent::Replay), ButtonIntent::Play, rail).is_none());
            assert!(selection_seek_target(range, f64::NAN).is_none());
            assert!(selection_timeline(range, at(end_us)).is_none());
        }
    }

    #[test]
    fn m27r_selection_header_and_narrow_rail_keep_exact_interval_and_presented_millis() {
        let range = ClipTrimRangeMs { start_ms: 17, end_ms: 1_440 };
        let version = Version(1, 2, 3, 4, 5);
        let mut tail = None;
        let mut final_readback = None;
        for pts in [0.017, 0.052_001, 0.161_004, 0.709_999, 1.278_125] {
            let rail = selection_readback(&mut tail, version, range, pts, None).unwrap();
            assert_eq!((rail.duration * 1e6).round() as u64, 1_423_000);
            assert_eq!((rail.position * 1e6).round() as u64, (pts * 1e6).round() as u64 - 17_000);
            final_readback = Some(rail);
        }
        let rail = final_readback.unwrap();
        assert_eq!(selection_time_label(rail, None, |_| true), "00:01.261125 / 00:01.423");
        assert_eq!(selection_time_label(rail, None, |s| s.chars().count() <= 13), "00:01.261125");
        assert_eq!(selection_header_label("Preview", range, |_| true),
            "Preview · 00:00.017 – 00:01.440 (00:01.423)");
        assert_eq!(selection_header_label("Preview", range, |s| s.chars().count() <= 9), "00:01.423");

        // A fractional terminal different from the selected/export duration is
        // real decoder evidence, not a reason to relabel a submitted picture
        // or to shorten the user's immutable source interval.
        let ended = selection_readback(&mut tail, version, range, 1.278_125, Some(1.310)).unwrap();
        assert_eq!(selection_time_label(ended, None, |_| true), "00:01.261125 / 00:01.293");
        assert_eq!(selection_header_label("Preview", range, |s| s.chars().count() <= 9), "00:01.423");
        assert_eq!(range.duration_ms(), 1423);
        let (target, resume) = selection_position_request(PlaybackAction::Seek(10.0), ButtonIntent::Replay, ended).unwrap();
        assert!(!resume);
        assert_eq!((selection_seek_target(range, target).unwrap()*1e6).round() as u64, 1_309_999);
        let axis = Rect::from_min_max(pos2(10.0,0.0),pos2(110.0,20.0));
        let view = RailView { proof: FrameProof { ticket: 42, decode_epoch: 9, verified: version },
            geometry: TimelineGeometry::new(axis,axis,1.0,1.0).unwrap(),
            duration_bits: ended.duration.to_bits(),
            seek_window: Some(SeekWindow::new(ButtonIntent::Replay, 1.423, Some(ended))) };
        let draft = RailDraft { view, input: RailInput::Keys, target: ended.duration };
        assert_eq!(selection_time_label(ended, Some(draft), |s| s.chars().count() <= 9), "00:01.292999");
        let next_version = Version(1, 2, 3, 4, 6);
        let reopened = selection_readback(&mut tail, next_version, range, 0.052_001, None).unwrap();
        assert!(tail.is_none());
        assert_eq!(selection_time_label(reopened,None, |_| true), "00:00.035001 / 00:01.423");
        assert!(draft.current(Some(RailView {
            proof: FrameProof { ticket: 43, verified: next_version, ..view.proof },
            duration_bits: reopened.duration.to_bits(),
            seek_window: Some(SeekWindow::new(ButtonIntent::Play, 1.423, Some(reopened))),
            ..view
        })).is_none());
    }


    #[test]
    fn m28g_selection_submillisecond_tail_labels_exact_playable_window_and_seek() {
        let range=ClipTrimRangeMs {start_ms:29_999,end_ms:30_000};
        let version=Version(1,2,3,4,5);
        let mut witness=None;
        let rail=selection_readback(&mut witness,version,range,29.999,Some(29.999_5)).unwrap();
        assert_eq!((rail.position,rail.duration),(0.0,0.000_5));
        assert_eq!(selection_time_label(rail,None,|_|true),"00:00.000000 / 00:00.000500");
        let seek=selection_position_request(PlaybackAction::Seek(rail.duration),ButtonIntent::Replay,rail).unwrap();
        assert!(!seek.1);
        let target=selection_seek_target(range,seek.0).unwrap();
        assert_eq!((target*1e6).round() as u64,29_999_499);
        assert_eq!(selection_readback_time(seek.0,rail.duration),"00:00.000499");
        // The smaller playable decoder tail cannot rewrite the ms export key.
        assert_eq!(range.duration_ms(),1);
        let next=selection_readback(&mut witness,version,range,target,None).unwrap();
        assert_eq!(selection_time_label(next,None,|_|true),"00:00.000499 / 00:00.000500");
        assert!(selection_timeline(range,30.0).is_none());
        let changed=selection_readback(&mut witness,Version(1,2,3,4,6),range,29.999,None).unwrap();
        assert_eq!(selection_time_label(changed,None,|_|true),"00:00.000 / 00:00.001");
        assert!(witness.is_none());
        let wide=RailRange::from_readback(1.000_499,2.0).unwrap();
        assert_eq!(selection_time_label(wide,None,|text|text.len()<=13),"00:01.000499");
        assert_eq!(ordinary_time_label(wide,None,|text|text.len()<=13),"00:01 / 00:02");
    }

    #[test]
    fn w52_selection_seek_uses_proved_tail_without_retiming_the_picture() {
        let version = Version(1, 2, 3, 4, 5);
        let next_version = Version(1, 2, 3, 4, 6);
        let range = ClipTrimRangeMs { start_ms: 5_000, end_ms: 10_000 };
        let mut witness = None;
        assert_eq!(selection_readback(&mut witness, version, range, 8.25, Some(8.1))
            .unwrap().duration, 5.0, "terminal before the submitted picture is not proof");
        let rail = selection_readback(&mut witness, version, range, 8.25, Some(8.5)).unwrap();
        assert_eq!((rail.position, rail.duration), (3.25, 3.5));
        let axis = Rect::from_min_max(pos2(10.0, 0.0), pos2(110.0, 20.0));
        let mut held = rail.position;
        for _ in 0..80 {
            held = rail.shifted(held, 0.1);
        }
        for action in [PlaybackAction::Seek(held),
            PlaybackAction::Seek(rail.pointer_target(axis, 1000.0).unwrap()),
            PlaybackAction::Button(ButtonIntent::SkipForward)]
        {
            let (relative, resume) = selection_position_request(action, ButtonIntent::Replay, rail).unwrap();
            assert!(!resume, "EOF positioning is not replay");
            let target = selection_seek_target(range, relative).unwrap();
            assert_eq!((target * 1e6).round() as u64, 8_499_999);
        }
        let repositioned = selection_readback(&mut witness, version, range, 7.0, None).unwrap();
        assert_eq!((repositioned.position, repositioned.duration), (2.0, 3.5));
        let changed_source = selection_readback(&mut witness, next_version, range, 7.0, None).unwrap();
        assert_eq!((changed_source.position, changed_source.duration), (2.0, 5.0));
        assert!(witness.is_none());
        assert!(selection_readback(&mut witness, next_version, range, 10.0, None).is_none());
    }

    #[test]
    fn w52_seek_draft_glyph_never_replaces_presented_thumb_or_crosses_relayout() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 300.0));
        let timeline = RailRange::from_readback(2.0, 8.0).unwrap();
        let window = SeekWindow::new(ButtonIntent::Play, 8.0, Some(timeline));
        let proof = FrameProof { ticket: 7, decode_epoch: 9, verified: Version(1, 2, 3, 4, 5) };
        let view = |rail, scale| RailView {
            proof, geometry: TimelineGeometry::new(rail,
                compute_sp_slider_geometry(rail_art(rail), 0.0, scale).track, 1.0, scale).unwrap(),
            duration_bits: timeline.duration.to_bits(), seek_window: Some(window),
        };
        let make_rail = |scale| Rect::from_min_size(pos2(20.0, 100.0), vec2(300.0, 44.0 * scale));
        let first = view(make_rail(1.0), 1.0);
        let stale = RailDraft { view: first, input: RailInput::Keys, target: 7.5 };
        for scale in [1.0, 1.5] {
            let rail = make_rail(scale);
            let current = view(rail, scale);
            assert_eq!(stale.current(Some(current)).is_some(), scale == 1.0);
            assert!(stale.current(Some(RailView {
                proof: FrameProof { decode_epoch: 10, ..proof }, ..first
            })).is_none());
            let draft = RailDraft { view: current, input: RailInput::Pointer,
                target: timeline.pointer_target(compute_sp_slider_geometry(rail_art(rail), 0.0, scale).track, 1000.0)
                    .unwrap() };
            let now = compute_sp_slider_geometry(rail_art(rail), 0.25, scale).handle_center;
            let target_fraction = (timeline.seek_position(draft.target) / timeline.duration) as f32;
            let pending = compute_sp_slider_geometry(rail_art(rail), target_fraction, scale).handle_center;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                draw_seek_rail(ui.painter(), rail, rail, scale, "", Some(timeline),
                    Some(draft), false, Color32::WHITE);
            });
            textures.finish(&mut out);
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Circle(circle) if circle.center == now && circle.fill != Color32::TRANSPARENT)));
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Circle(circle) if circle.center == pending && circle.fill == Color32::TRANSPARENT)));
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Circle(circle) if circle.center == pending && circle.fill != Color32::TRANSPARENT)));
        }
    }

    #[test]
    fn w52_scrub_preview_and_keyboard_target_use_the_half_open_selection() {
        let axis = Rect::from_min_max(pos2(10.0, 0.0), pos2(110.0, 20.0));
        let geometry = TimelineGeometry::new(axis, axis, 1.0, 1.0).unwrap();
        let proof = FrameProof { ticket: 7, decode_epoch: 9, verified: Version(1, 2, 3, 4, 5) };
        let as_us = |seconds: f64| (seconds * 1e6).round() as u64;
        for length_ms in [1_u64, 7, 35, 404, 5_000] {
            let range = ClipTrimRangeMs { start_ms: 17, end_ms: 17 + length_ms };
            let rail = selection_timeline(range, 0.017).unwrap();
            let window = SeekWindow::new(ButtonIntent::Replay, rail.duration, Some(rail));
            let view = RailView { proof, geometry, duration_bits: rail.duration.to_bits(), seek_window: Some(window) };
            let mut key_target = rail.shifted(0.0, rail.edit_step(true));
            assert!(key_target > 0.0 && key_target < rail.duration);
            for _ in 0..48 {
                key_target = rail.shifted(key_target, rail.edit_step(true));
            }
            for (input, target) in [(RailInput::Pointer, rail.pointer_target(axis, 1_000.0).unwrap()),
                (RailInput::Keys, key_target)]
            {
                let draft = RailDraft { view, input, target };
                let (relative, resume) =
                    selection_position_request(PlaybackAction::Seek(target), ButtonIntent::Replay, rail).unwrap();
                assert!(!resume, "positioning at the tail isn't replay");
                assert_eq!(as_us(relative), length_ms * 1_000 - 1);
                let label = selection_time_label(rail, Some(draft), |_| true);
                assert_eq!(label, rail_draft_label(
                    &format!("{} / {}", format_trim_ms(0), format_trim_ms(length_ms)),
                    format!("{}999", format_trim_ms(length_ms - 1)), input, |_| true));
                assert_eq!(as_us(selection_seek_target(range, relative).unwrap()), range.end_ms * 1_000 - 1);
                assert!(draft.current(Some(RailView {
                    proof: FrameProof { ticket: 8, ..proof }, ..view
                })).is_none(), "a replacement clip cannot carry the old edge target");
            }
            let (replay, resume) = selection_position_request(
                PlaybackAction::Button(ButtonIntent::Replay), ButtonIntent::Replay, rail).unwrap();
            assert!(resume);
            assert_eq!(as_us(selection_seek_target(range, replay).unwrap()), 17_000);
        }
        assert_eq!(RailRange::from_readback(0.4, 1.0).unwrap().edit_step(false), 0.1);
    }

    #[test]
    fn w52_trim_preview_rail_epoch_and_terminal_phase_retire_held_touch() {
        let axis = Rect::from_min_max(pos2(10.0, 0.0), pos2(110.0, 20.0));
        let range = ClipTrimRangeMs { start_ms: 29_999, end_ms: 30_000 };
        let timeline = selection_timeline(range, 29.999).unwrap();
        let witness = |epoch, phase| RailView {
            proof: button_view(7, epoch, 29.999, 1, phase).proof,
            geometry: TimelineGeometry::new(axis, axis, 1.5, 1.5).unwrap(),
            duration_bits: timeline.duration.to_bits(),
            seek_window: Some(SeekWindow::new(phase, timeline.duration, Some(timeline))),
        };
        let (playing, ended, next) = (witness(9, ButtonIntent::Pause), witness(9, ButtonIntent::Replay),
            witness(10, ButtonIntent::Pause));
        let contact = Some((egui::TouchDeviceId(5), egui::TouchId(4)));
        let neutral = TimelinePointerSample { live: true, ..Default::default() };
        let press = TimelinePointerSample { pressed: true, down: true, captured_press: true,
            drag_x: Some(10.0), touch: contact, touch_start: true, ..neutral };
        let release = TimelinePointerSample { released_x: Some(110.0), touch: contact,
            touch_end: true, ..neutral };
        for (phase, expected) in [(playing, Some(110.0)), (ended, None), (next, None)] {
            let mut pointer = TimelinePointer::default();
            pointer.observe(1, Some(playing), neutral);
            assert!(pointer.observe(2, Some(playing), press).started);
            assert_eq!(pointer.observe(3, Some(phase), release).committed_x, expected);
        }
    }

    #[test]
    fn w41_selection_preview_ms_has_exact_half_open_fractional_bounds() {
        for (start,end,first,inside,exclusive) in [(100,400,0.1,0.399999,0.4),
            (9000,9400,9.0,9.399999,9.4)]
        {
            let range=ClipTrimRangeMs{start_ms:start,end_ms:end};
            assert!(selection_frame_allowed(range,9,9,true,first));
            assert!(selection_frame_allowed(range,9,9,true,inside));
            assert!(!selection_frame_allowed(range,9,9,true,exclusive));
            assert!(!selection_frame_allowed(range,9,9,true,first-0.000001));
            assert!(!selection_frame_allowed(range,9,8,true,inside));
            assert!(!selection_frame_allowed(range,9,9,false,inside));
            assert!(!selection_must_stop(range,9,inside,false,Some((9,inside)),true));
            assert!(selection_must_stop(range,9,exclusive,false,Some((9,inside)),true));
        }
        assert_eq!(playback_readback_ms(0.1,0.5),"00:00.100");
        assert_eq!(playback_readback_ms(0.5,0.5),"00:00.500");
        assert_eq!(playback_readback_ms(1.001,9.4),"00:01.001");
    }

    #[test]
    fn w47_selection_preview_does_not_own_a_reopened_draft_or_changed_source_range() {
        let fixture = Fixture::new();
        let key = TrimReviewKey { source: fixture.a.clone(),
            stamp: recording::TrimSourceStamp::read(&fixture.a).unwrap(),
            range: ClipTrimRangeMs { start_ms: 1_000, end_ms: 3_000 }, total: 8_000, header_ms: Some(8_000) };
        let preview = SelectionPreview { key: key.clone(), launch_epoch: 5, draft_instance: 17 };
        assert!(preview.matches(Some((17, &key)), 5, || true));
        assert!(!preview.matches(Some((17, &key)), 5, || false));
        assert!(!preview.matches(Some((17, &key)), 6, || panic!("old login cannot read the source")));
        assert!(!preview.matches(Some((18, &key)), 5, || panic!("replaced draft cannot read the source")));
        assert!(!preview.owns_draft(Some((18, &key))), "same source/range in a reopened draft is new");
        assert!(!preview.owns_draft(None));
        let other = TrimReviewKey { range: ClipTrimRangeMs { start_ms: 1_000, end_ms: 4_000 }, ..key.clone() };
        assert!(!preview.owns_draft(Some((17, &other))));
        let other = TrimReviewKey { source: fixture.root.join("other.mp4"), ..key.clone() };
        assert!(!preview.owns_draft(Some((17, &other))));
        assert!(!preview.bounds_ok(3.0));
    }

    #[test]
    fn w40_c51_scrub_clock_is_the_read_back_frame_until_real_eof() {
        let duration = 18_123.432_001;
        let pts = 18_123.400_002;
        let actual = RailRange::from_presented(pts, duration, None).unwrap();
        assert_eq!(actual.position, pts);
        assert_eq!(actual.shifted(actual.position, -5.0), pts - 5.0);
        assert_eq!(RailRange::from_presented(pts,duration,Some(duration)).unwrap().position,duration);
        let real_end=pts+(duration-pts)*0.5;
        assert_eq!(RailRange::from_presented(pts,duration,Some(real_end)).unwrap().position,real_end);
        assert!(RailRange::from_presented(f64::NAN,duration,Some(duration)).is_none());
        assert!(RailRange::from_presented(-0.001,duration,None).is_none());
        assert!(RailRange::from_presented(pts,0.0,None).is_none());
        assert!(RailRange::from_presented(pts,duration,Some(pts-0.001)).is_none());
        let axis = Rect::from_min_max(pos2(8.0, 4.0), pos2(1032.0, 44.0));
        assert_eq!(actual.pointer_target(axis, axis.left()), Some(0.0));
        assert_eq!(actual.pointer_target(axis, axis.center().x), Some(duration * 0.5));
        assert_eq!(actual.pointer_target(axis, axis.right()), Some(duration));
    }

    #[test]
    fn w52_seek_after_eof_is_positioning_not_implicit_replay() {
        use video::Status::{Ended, Paused, Playing};
        let end = 7.25;
        let rail = RailRange::from_presented(7.24, end, Some(end)).unwrap();
        let skip = rail.shifted(rail.position, -5.0);
        for requested in [skip, 3.75, end] {
            let ended = rail.seek_request(requested, Ended).unwrap();
            assert!(ended.pause_before_seek);
            assert_eq!(ended.position, rail.seek_position(requested));
            for status in [Paused, Playing] {
                assert_eq!(rail.seek_request(requested, status).unwrap(),
                    OrdinarySeek { position: ended.position, pause_before_seek: false });
            }
        }
        assert!(rail.seek_request(f64::NAN, Ended).is_none());
        assert_eq!(ButtonIntent::transport(false, true), ButtonIntent::Replay);
        assert_eq!(ButtonIntent::transport(true, false), ButtonIntent::Play);
    }

    #[test]
    fn w52_first_tail_scrub_displays_actual_decoder_pts_before_eof_readback() {
        let verified=Version(1,2,3,4,5);
        let replacement=Version(1,2,3,4,6);
        let mut witness=None;
        let nominal=8.0;
        let screen=Rect::from_min_max(pos2(8.0,4.0),pos2(1032.0,44.0));
        let initial=ProvedPlaybackTail::timeline(&mut witness,verified,0.037,nominal,None).unwrap();
        let asked=initial.seek_position(initial.pointer_target(screen,screen.right()).unwrap());
        assert_eq!((asked*1e6).round() as i64,7_999_999);
        // Table and codec worker may safely retreat to a real picture
        // before the nominal boundary. The rail is a submitted frame
        // readback, not another place to repeat the requested seek clock.
        let decoded=ProvedPlaybackTail::timeline(&mut witness,verified,7.2,nominal,None).unwrap();
        let proved = ProvedPlaybackTail::ordinary_timeline(&mut witness,verified,7.2,nominal,None,Some(7.23)).unwrap();
        assert_eq!(proved.position, 7.2);
        assert_eq!(proved.duration, 7.23);
        assert_eq!((proved.seek_position(7.90) * 1e6).round() as i64, 7_229_999);
        assert_eq!(ProvedPlaybackTail::ordinary_timeline(&mut witness,verified,7.2,nominal,None,Some(7.1)).unwrap().duration, nominal);
        assert_eq!(decoded.position,7.2);
        assert!(decoded.position<asked && witness.is_none());
        let end=ProvedPlaybackTail::timeline(&mut witness,verified,7.2,nominal,Some(7.23)).unwrap();
        assert_eq!(end.position,7.23);
        assert_eq!((end.seek_position(end.duration)*1e6).round() as i64,7_229_999);
        let other=ProvedPlaybackTail::timeline(&mut witness,replacement,0.037,nominal,None).unwrap();
        assert_eq!(other.duration,nominal);
        assert!(witness.is_none());
    }


    #[test]
    fn m43c_replay_and_repeat_scrubs_use_the_current_picture_bound_not_the_previous_eof() {
        let source = Version(1, 2, 3, 4, 5);
        let mut tail = None;
        let nominal = 8.0;
        for (old_end, fresh_end) in [(6.0, 7.25), (7.25, 5.5), (5.5, 8.0)] {
            let terminal = ProvedPlaybackTail::ordinary_timeline(
                &mut tail, source, old_end - 0.04, nominal, Some(old_end), None,
            ).unwrap();
            assert_eq!((terminal.position, terminal.duration), (old_end, old_end));
            for invalid in [f64::NAN, 8.5, 0.0, 0.01] {
                let ignored = ProvedPlaybackTail::ordinary_timeline(
                    &mut tail, source, 0.04, nominal, None, Some(invalid),
                ).unwrap();
                assert_eq!((ignored.position, ignored.duration), (0.04, old_end));
            }
            // Replay / seek back to the start: a current frame, not the old
            // last frame or its terminal clock, supplies the displayed PTS.
            let fresh = ProvedPlaybackTail::ordinary_timeline(
                &mut tail, source, 0.04, nominal, None, Some(fresh_end),
            ).unwrap();
            assert_eq!((fresh.position, fresh.duration), (0.04, fresh_end));
            assert_eq!(fresh.seek_request(nominal, video::Status::Paused).unwrap(),
                OrdinarySeek { position: fresh_end - 0.000_001, pause_before_seek: false });
            assert!(tail.is_none(), "a superseded EOF must not resurface on a later scrub");
            let next = ProvedPlaybackTail::ordinary_timeline(
                &mut tail, source, 1.0, nominal, None, None,
            ).unwrap();
            assert_eq!((next.position, next.duration), (1.0, nominal));
        }
    }

    #[test]
    fn m43n_eof_replay_and_rapid_scrubs_commit_only_the_latest_proved_release() {
        let verified = Version(1, 2, 3, 4, 5);
        let terminal = FrameProof { ticket: 17, decode_epoch: 10, verified };
        let replay = FrameProof { decode_epoch: 11, ..terminal };
        let first_seek = FrameProof { decode_epoch: 12, ..terminal };
        let next_seek = FrameProof { decode_epoch: 13, ..terminal };
        let reopened = FrameProof { ticket: 18, ..next_seek };
        let nominal = 8.0;
        let axis = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 10.0));
        let geometry = TimelineGeometry::new(axis, axis, 1.0, 1.0).unwrap();
        let mut tail = None;
        let eof = ProvedPlaybackTail::ordinary_timeline(
            &mut tail, verified, 5.96, nominal, Some(6.0), None,
        ).unwrap();
        let after_replay = ProvedPlaybackTail::ordinary_timeline(
            &mut tail, verified, 0.04, nominal, None, Some(7.25),
        ).unwrap();
        let after_first = ProvedPlaybackTail::ordinary_timeline(
            &mut tail, verified, 3.61, nominal, None, Some(7.25),
        ).unwrap();
        assert_eq!((eof.position, eof.duration), (6.0, 6.0));
        assert_eq!((after_replay.position, after_replay.duration), (0.04, 7.25));
        let view = |proof, intent, range: RailRange| RailView {
            proof, geometry, duration_bits: range.duration.to_bits(),
            seek_window: Some(SeekWindow::new(intent, nominal, Some(range))),
        };
        let eof_view = view(terminal, ButtonIntent::transport(false, true), eof);
        let playing = view(replay, ButtonIntent::transport(false, false), after_replay);
        let fresh = view(first_seek, ButtonIntent::transport(false, false), after_first);
        let paused = view(next_seek, ButtonIntent::transport(true, false), after_first);
        let replacement = RailView { proof: reopened, ..paused };
        let idle = TimelinePointerSample { live: true, ..Default::default() };
        let press = |x| TimelinePointerSample {
            pressed: true, down: true, captured_press: true, drag_x: Some(x), ..idle
        };
        let release = |x| TimelinePointerSample { released_x: Some(x), ..idle };
        let captured = |proof: FrameProof, current: RailView, x: f32, range: RailRange| {
            let action = PlaybackAction::Seek(range.pointer_target(axis, x).unwrap());
            let PlaybackAction::Seek(requested) = action else { unreachable!() };
            action.receipt_current(Some(proof), Some(current.proof),
                current.seek_window.unwrap(), current.seek_window).then_some(requested)
        };

        let mut pointer = TimelinePointer::default();
        let replay_action = PlaybackAction::Button(ButtonIntent::Replay);
        let eof_window = eof_view.seek_window.unwrap();
        assert!(replay_action.receipt_current(Some(terminal), Some(terminal), eof_window,
            Some(eof_window)));
        assert!(!replay_action.receipt_current(Some(terminal), Some(replay), eof_window,
            playing.seek_window));
        pointer.observe(1, Some(eof_view), idle);
        assert!(pointer.observe(2, Some(eof_view), press(90.0)).started);
        assert!(pointer.observe(3, None, release(90.0)).committed_x.is_none(),
            "replay retires the EOF rail during the decode gap");
        pointer.observe(4, Some(playing), idle);
        assert!(pointer.observe(5, Some(playing), press(25.0)).started);
        let first_x = pointer.observe(6, Some(playing), release(50.0)).committed_x.unwrap();
        let first = captured(replay, playing, first_x, after_replay).unwrap();
        assert_eq!(first, 3.625);
        assert!(captured(replay, fresh, first_x, after_replay).is_none(),
            "same bounds and transport cannot reapply an older epoch's receipt");
        assert!(!after_replay.seek_request(first, video::Status::Playing).unwrap().pause_before_seek);

        let seek_id = Id::new(("managed-clip", terminal.ticket, 7_usize));
        let back_id = Id::new(("managed-clip", terminal.ticket, 3_usize));
        let waiting = [(seek_id, false)];
        let visible = [(seek_id, true)];
        let mut focus = RailFocusRecovery::default();
        assert_eq!(focus.observe(Some(seek_id), back_id, waiting, true, false, false), None);
        pointer.observe(7, None, idle);
        assert_eq!(focus.observe(Some(back_id), back_id, visible, false, true, false), None);
        pointer.observe(8, Some(fresh), idle);
        assert_eq!(focus.observe(Some(back_id), back_id, visible, false, false, false),
            Some(seek_id), "restore only focus after the fresh rail and a neutral pointer");
        assert!(pointer.observe(9, Some(fresh), press(75.0)).started);
        let last_x = pointer.observe(10, Some(fresh), release(axis.right())).committed_x.unwrap();
        let last = captured(first_seek, fresh, last_x, after_first).unwrap();
        let target = after_first.seek_request(last, video::Status::Playing).unwrap();
        assert_eq!((target.position * 1e6).round() as u64, 7_249_999);
        assert!(!target.pause_before_seek);
        assert!(captured(first_seek, paused, last_x, after_first).is_none());
        assert!(eof.seek_request(first, video::Status::Ended).unwrap().pause_before_seek);

        pointer.observe(11, Some(paused), idle);
        assert!(pointer.observe(12, Some(paused), press(80.0)).started);
        assert_eq!(focus.observe(Some(seek_id), back_id, waiting, true, false, false), None);
        assert_eq!(focus.observe(Some(back_id), back_id, waiting, true, true, true), None);
        assert_eq!(focus.observe(Some(back_id), back_id, visible, false, false, false), None,
            "explicit Back abandons this rail's pending restoration");
        assert_eq!(player_exit(Some(PlaybackAction::Back), Some(PlaybackNotice::DecodeFailed)),
            Some(PlayerExit::Back));
        assert!(pointer.observe(13, Some(replacement), release(80.0)).committed_x.is_none(),
            "Back and reopening the same clip cannot transfer the old release");
        pointer.observe(14, Some(replacement), idle);
        assert!(pointer.observe(15, Some(replacement), press(0.0)).started);
        let restart_x = pointer.observe(16, Some(replacement), release(0.0)).committed_x.unwrap();
        let restart = captured(reopened, replacement, restart_x, after_first).unwrap();
        assert_eq!(after_first.seek_request(restart, video::Status::Paused).unwrap(),
            OrdinarySeek { position: 0.0, pause_before_seek: false });
    }

    #[test]
    fn m43c_invalid_first_picture_of_a_refreshed_window_does_not_rearm_old_eof() {
        let source = Version(1, 2, 3, 4, 5);
        let changed_source = Version(1, 2, 3, 4, 6);
        for (observed, nominal, pts) in [(source, 4.0, 5.96), (changed_source, 8.0, f64::NAN)] {
            let mut tail = None;
            ProvedPlaybackTail::ordinary_timeline(
                &mut tail, source, 5.96, 8.0, Some(6.0), None,
            ).unwrap();
            assert!(ProvedPlaybackTail::ordinary_timeline(
                &mut tail, observed, pts, nominal, None, None,
            ).is_none(), "do not publish an invalid or out-of-window picture");
            let replay = ProvedPlaybackTail::ordinary_timeline(
                &mut tail, source, 0.04, 8.0, None, None,
            ).unwrap();
            assert_eq!((replay.position, replay.duration), (0.04, 8.0),
                "returning to old metadata cannot resurrect its retired EOF");
        }
    }

    #[test]
    fn m43c_updated_tail_rejects_old_seek_release_even_before_the_picture_epoch_changes() {
        let proof = FrameProof { ticket: 11, decode_epoch: 3, verified: Version(1, 2, 3, 4, 5) };
        let nominal = 8.0;
        let mut tail = None;
        ProvedPlaybackTail::ordinary_timeline(
            &mut tail, proof.verified, 5.96, nominal, Some(6.0), None,
        ).unwrap();
        let old = SeekWindow::new(ButtonIntent::Play, nominal, ProvedPlaybackTail::ordinary_timeline(
            &mut tail, proof.verified, 0.04, nominal, None, None,
        ));
        let current = SeekWindow::new(ButtonIntent::Play, nominal, ProvedPlaybackTail::ordinary_timeline(
            &mut tail, proof.verified, 0.04, nominal, None, Some(7.25),
        ));
        let seek = PlaybackAction::Seek(6.0);
        assert!(!seek.receipt_current(Some(proof), Some(proof), old, Some(current)));
        assert!(seek.receipt_current(Some(proof), Some(proof), current, Some(current)));
        // Even identical rail geometry and nominal duration cannot authorize
        // a release across a second seek or a rapid switch to another clip.
        for replaced in [FrameProof { decode_epoch: 4, ..proof }, FrameProof { ticket: 12, ..proof }] {
            assert!(!seek.receipt_current(Some(proof), Some(replaced), current, Some(current)));
        }
        let ended = ProvedPlaybackTail::ordinary_timeline(
            &mut tail, proof.verified, 7.0, nominal, Some(7.1), Some(7.25),
        ).unwrap();
        assert_eq!((ended.position, ended.duration), (7.1, 7.1),
            "a real current EOF still wins over a picture-only bound");
    }

    #[test]
    fn w52_proved_local_tail_bounds_seek_without_fabricating_picture_time() {
        let mut witness = None;
        let verified = Version(1, 2, 3, 4, 5);
        let replacement = Version(1, 2, 3, 4, 6);
        let nominal = 8.0;
        let terminal = 7.25;
        let axis = Rect::from_min_max(pos2(8.0, 4.0), pos2(1032.0, 44.0));
        let first = ProvedPlaybackTail::timeline(&mut witness, verified, 0.037, nominal, None).unwrap();
        assert_eq!(first.position, 0.037, "nonzero first picture is not relabelled zero");
        assert_eq!(first.duration, nominal, "never guess a terminal from a normal frame");
        let tail = ProvedPlaybackTail::timeline(&mut witness, verified, 7.24, nominal, Some(terminal)).unwrap();
        assert_eq!(tail.position, terminal);
        let pointer_end = tail.pointer_target(axis, axis.right()).unwrap();
        assert_eq!(pointer_end, terminal);
        for target in [pointer_end, tail.shifted(7.24, 5.0)] {
            assert_eq!((tail.seek_position(target) * 1_000_000.0).round() as u64, 7_249_999);
        }
        let replay = ProvedPlaybackTail::timeline(&mut witness, verified, 0.037, nominal, None).unwrap();
        assert_eq!(replay.position, 0.037);
        assert_eq!(replay.duration, terminal);
        let next = ProvedPlaybackTail::timeline(&mut witness, replacement, 0.037, nominal, None).unwrap();
        assert_eq!(next.duration, nominal);
        assert!(witness.is_none());
        assert!(ProvedPlaybackTail::timeline(&mut witness, verified, 7.24, nominal, Some(7.1)).is_none());
    }

    #[test]
    fn w25_coder10_scrub_clamps_to_real_clock_and_rejects_unknown_or_invalid_bounds() {
        let axis = Rect::from_min_max(pos2(10.0, 0.0), pos2(110.0, 4.0));
        let t = RailRange::from_readback(18.0, 40.0).unwrap();
        assert_eq!(t.position, 18.0);
        assert_eq!(t.pointer_target(axis, 0.0), Some(0.0));
        assert_eq!(t.pointer_target(axis, 60.0), Some(20.0));
        assert_eq!(t.pointer_target(axis, 200.0), Some(40.0));
        assert_eq!(t.pointer_target(axis, f32::NAN), None);
        assert_eq!(t.pointer_target(Rect::ZERO, 0.0), None);
        assert_eq!(t.shifted(2.0, -5.0), 0.0);
        assert_eq!(t.shifted(38.0, 5.0), 40.0);
        assert!(RailRange::from_readback(1.0, 0.0).is_none());
        assert!(RailRange::from_readback(1.0, f64::INFINITY).is_none());
        assert!(RailRange::from_readback(f64::NAN, 30.0).is_none());
        assert_eq!(playback_time(3661.9), "01:01:01");
        // C38 signed the real fractional-ms display for ordinary and
        // selection readback. Keep the old short/long coverage at that precision.
        assert_eq!(playback_readback_ms(0.125,0.5), "00:00.125");
        assert_eq!(playback_readback_ms(0.5,0.5), "00:00.500");
        assert_eq!(playback_readback_ms(2.8,10.0), "00:02.800");
    }

    #[test]
    fn w25_coder10_pointer_and_key_drafts_expire_on_ticket_epoch_or_index_change() {
        let proof = FrameProof {
            ticket: 11, decode_epoch: 3, verified: Version(1, 2, 3, 4, 5),
        };
        for input in [RailInput::Pointer, RailInput::Keys] {
            let axis = Rect::from_min_max(pos2(4.0, 1.0), pos2(96.0, 8.0));
            let view = RailView { proof, geometry: TimelineGeometry::new(axis, axis, 1.0, 1.0).unwrap(), duration_bits: 40.0_f64.to_bits(), seek_window: None };
            let draft = RailDraft { view, input, target: 15.0 };
            assert_eq!(draft.current(Some(view)).unwrap().target, 15.0);
            assert!(draft.current(None).is_none());
            assert!(draft.current(Some(RailView { proof: FrameProof { ticket: 12, ..proof }, ..view })).is_none());
            assert!(draft.current(Some(RailView { proof: FrameProof { decode_epoch: 4, ..proof }, ..view })).is_none());
            assert!(draft.current(Some(RailView { proof: FrameProof { verified: Version(1, 2, 3, 4, 6), ..proof }, ..view })).is_none());
        }
    }

    #[test]
    fn w38_rail_witness_requires_previous_complete_same_duration_rect_and_decode_ticket() {
        let proof=FrameProof { ticket:11, decode_epoch:3, verified:Version(1,2,3,4,5) };
        let rail=Rect::from_min_size(pos2(0.,0.),vec2(100.,20.));
        let axis=Rect::from_min_size(pos2(5.,10.),vec2(90.,4.));
        let view=RailView { proof, geometry: TimelineGeometry::new(rail, axis, 1.0, 1.0).unwrap(),
            duration_bits: 1.2_f64.to_bits(), seek_window: None };
        let mut pointer=TimelinePointer::default();
        let mut observe = |frame, view| pointer.observe(frame,view,
            TimelinePointerSample { live:true, ..Default::default() }).continuous;
        assert!(!observe(1,None)); // loading
        assert!(!observe(2,Some(view))); // first ready paint, old down cannot arm
        assert!(observe(3,Some(view)));
        assert!(!observe(4,Some(RailView{ duration_bits:1.1_f64.to_bits(),..view })));
        assert!(!observe(5,Some(view)));
        assert!(!observe(6,Some(RailView{ geometry:TimelineGeometry::new(rail,axis.translate(vec2(1.,0.)),1.0,1.0).unwrap(),..view })));
        assert!(!observe(7,None)); // input cancelled or clipped
        assert!(!observe(8,Some(view)));
        assert!(!observe(9,Some(RailView{ proof:FrameProof{ticket:12,..proof},..view })));
        assert!(!observe(10,Some(view)));
        assert!(!observe(12,Some(view))); // hidden frame
        assert!(observe(13,Some(view)));
    }

    #[test]
    fn w38_selection_buttons_cannot_reuse_old_held_mute_or_sound_intent() {
        let mut gesture=ButtonGesture::default();
        let focus=Some(Id::new("selection-choice"));
        let muted=button_view(11,3,1.0,1,ButtonIntent::SelectionMuted);
        let sound=button_view(11,3,1.0,2,ButtonIntent::SelectionSound);
        assert_eq!(gesture.observe(1,None,mouse_button(false, false), (false,false),focus,focus),None);
        assert_eq!(gesture.observe(2,Some(muted),mouse_button(true, true), (false,true),focus,focus),None);
        assert_eq!(gesture.observe(3,Some(muted),mouse_button(false, false), (true,false),focus,focus),None);
        assert_eq!(gesture.observe(4,Some(muted),mouse_button(true, true), (false,true),focus,focus),None);
        assert_eq!(gesture.observe(5,Some(sound),mouse_button(false, false), (true,false),focus,focus),None);
        assert_eq!(gesture.observe(6,Some(sound),mouse_button(true, true), (false,true),focus,focus),None);
        assert_eq!(gesture.observe(7,Some(sound),mouse_button(false, false), (true,false),focus,focus),Some(ButtonIntent::SelectionSound));
    }

    #[test]
    fn w25_coder10_deadline_rejects_even_an_otherwise_current_receipt() {
        let before = Instant::now();
        for limit in [INITIAL_CHECK_LIMIT, RECHECK_LIMIT] {
            let deadline = before + limit;
            assert_eq!(proof_before_deadline(before, deadline), Ok(()));
            assert_eq!(proof_before_deadline(deadline, deadline), Err(PlaybackNotice::CheckTimedOut));
            assert_eq!(proof_before_deadline(deadline + SETTLE, deadline), Err(PlaybackNotice::CheckTimedOut));
        }
    }

    #[test]
    fn w42_managed_selection_size_is_not_a_full_or_mp4_override() {
        let small=video::LOCAL_MAX_BYTES;
        let cap=video::LOCAL_MANAGED_MAX_FILE_BYTES;
        let selection=Some(ClipTrimRangeMs{start_ms:17,end_ms:421});
        let empty=Some(ClipTrimRangeMs{start_ms:17,end_ms:17});
        for container in [RecordingAssetContainer::Mp4,RecordingAssetContainer::Matroska] {
            assert!(preview_size_allowed(container,small,None));
            assert_eq!(preview_size_allowed(container,small+1,None), container == RecordingAssetContainer::Matroska);
            assert!(!preview_size_allowed(container,0,selection));
            assert!(!preview_size_allowed(container,small,empty));
        }
        assert!(preview_size_allowed(RecordingAssetContainer::Mp4,small,selection));
        assert!(!preview_size_allowed(RecordingAssetContainer::Mp4,small+1,selection));
        assert!(preview_size_allowed(RecordingAssetContainer::Matroska,small+1,selection));
        assert!(preview_size_allowed(RecordingAssetContainer::Matroska,cap,selection));
        assert!(!preview_size_allowed(RecordingAssetContainer::Matroska,cap+1,selection));
        assert!(!managed_preview(RecordingAssetContainer::Mp4,small+1,selection));
        assert!(!managed_preview(RecordingAssetContainer::Matroska,small,None));
        assert!(managed_preview(RecordingAssetContainer::Matroska,small+1,None));
        assert!(managed_preview(RecordingAssetContainer::Matroska,small,selection));
        assert!(preview_size_allowed(RecordingAssetContainer::Matroska,cap,None));
        assert!(!preview_size_allowed(RecordingAssetContainer::Matroska,cap+1,None));
    }

    #[test]
    fn w42_managed_stream_digest_requires_complete_eof_length_and_current_actor() {
        use sha2::{Digest,Sha256};
        use std::io::{Cursor,Read};
        struct BoundedRead<'a> { input:Cursor<&'a [u8]>, calls:usize, eof:bool }
        impl Read for BoundedRead<'_> {
            fn read(&mut self,buf:&mut [u8])->std::io::Result<usize>{
                assert!(buf.len()<=64*1024);
                self.calls+=1;
                // Force short reads so the full stream and explicit EOF are
                // essential; never create a large test file.
                let cap=buf.len().min(3);
                let n=self.input.read(&mut buf[..cap])?;
                self.eof |= n==0;
                Ok(n)
            }
        }
        let bytes=b"synthetic source bytes";
        let expected=format!("{:x}",Sha256::digest(bytes));
        let source=|bytes:&'static [u8]| BoundedRead{input:Cursor::new(bytes),calls:0,eof:false};
        let mut exact=source(bytes);
        assert!(verify_stream_digest(&mut exact,bytes.len() as u64,&expected,||true));
        assert!(exact.eof && exact.calls>2);
        let mut replaced=source(b"synthetic source byteX");
        assert!(!verify_stream_digest(&mut replaced,bytes.len() as u64,&expected,||true));
        assert!(replaced.eof, "same length is not the original publication digest");
        let mut short=source(b"synthetic");
        assert!(!verify_stream_digest(&mut short,bytes.len() as u64,&expected,||true));
        assert!(short.eof);
        let mut extra=source(b"synthetic source bytes plus");
        assert!(!verify_stream_digest(&mut extra,bytes.len() as u64,&expected,||true));
        let mut huge_logical=source(bytes);
        assert!(!verify_stream_digest(&mut huge_logical,video::LOCAL_MAX_BYTES+1,&expected,||true));
        let mut wrong=source(bytes);
        assert!(!verify_stream_digest(&mut wrong,bytes.len() as u64,&"0".repeat(64),||true));
        let mut revoked=source(bytes);
        let mut checks=0;
        assert!(!verify_stream_digest(&mut revoked,bytes.len() as u64,&expected,||{checks+=1;checks<4}));
        assert!(!revoked.eof);
        let mut expired=source(bytes);
        assert!(!verify_stream_digest(&mut expired,bytes.len() as u64,&expected,||false));
        assert_eq!(expired.calls,0);
    }

    #[test]
    fn w25_coder10_mkv_admission_requires_same_owner_app_path_and_manifest_container() {
        let fixture = Fixture::new();
        let mut asset = fixture.publication.asset.clone();
        assert!(receipt_matches(&asset, 7, 11, &fixture.a));
        let mkv = fixture.root.join("fixture.MKV");
        asset.path = mkv.clone();
        assert!(!receipt_matches(&asset, 7, 11, &mkv));
        asset.container = RecordingAssetContainer::Matroska;
        assert!(receipt_matches(&asset, 7, 11, &mkv));
        assert!(receipt_matches(&asset, 7, 0, &mkv)); // Account-wide private gallery.
        assert!(!receipt_matches(&asset, 8, 11, &mkv));
        assert!(!receipt_matches(&asset, 7, 12, &mkv));
        assert!(!receipt_matches(&asset, 0, 11, &mkv));
        assert!(!receipt_matches(&asset, 7, 11, &fixture.root.join("other.mkv")));
        assert!(preview_container(Path::new("external.webm")).is_none());
    }

    // These fixtures are synthetic byte strings, not playable media. The
    // signed authority still reads real private manifests and hashes the FD.
    fn private_bytes(path: &Path, bytes: &[u8]) {
        use std::io::Write;
        OpenOptions::new().create_new(true).write(true).mode(0o600)
            .open(path).unwrap().write_all(bytes).unwrap();
    }

    fn asset_json(path: &Path, job: u64, app: u32, bytes: &[u8]) -> Vec<u8> {
        use sha2::{Digest, Sha256};
        serde_json::to_vec(&serde_json::json!({
            "scope": { "account": 7, "app_id": app, "session": 1, "output": "fixture" },
            "job_id": job,
            "path": path,
            "duration_ms": 1000,
            "container": recording::RecordingAssetContainer::Mp4,
            "sha256": format!("{:x}", Sha256::digest(bytes)),
            "stamp": recording::TrimSourceStamp::read(path).unwrap(),
        })).unwrap()
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        a: PathBuf,
        publication: Publication,
    }
    impl Fixture {
        fn new() -> Self {
            use std::os::unix::fs::DirBuilderExt;
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            std::fs::DirBuilder::new().mode(0o700).create(root.join(".assets-v1")).unwrap();
            let a = root.join("A.mp4");
            private_bytes(&a, b"synthetic A");
            private_bytes(&root.join(".assets-v1/7-1.json"), &asset_json(&a, 1, 11, b"synthetic A"));
            let asset = recording::owned_recording_asset(&root, 7, &a).unwrap();
            let publication = Publication::pin(&root, &File::open(&root).unwrap(), File::open(&a).unwrap(), asset, None).unwrap();
            Self { _tmp: tmp, root, a, publication }
        }

        fn verify(&self) -> Option<Version> {
            self.publication.verify(Instant::now() + RECHECK_LIMIT, &AtomicBool::new(false))
        }
    }

    #[test]
    fn w20_coder12_other_app_stages_do_not_revoke_a() {
        let f = Fixture::new();
        let p = &f.publication;
        let before = f.verify().unwrap();
        let b = f.root.join("B.mp4");
        private_bytes(&b, b"synthetic B");
        assert_eq!(p.current_version(), Some(before)); // gallery root version is irrelevant

        let staged = f.root.join(".assets-v1/.stage-B");
        private_bytes(&staged, &asset_json(&b, 2, 22, b"synthetic B"));
        let during = f.verify().unwrap();
        assert_ne!(during, before);
        assert_eq!(p.current_version(), Some(during));
        std::fs::rename(staged, f.root.join(".assets-v1/7-2.json")).unwrap();
        let after = f.verify().unwrap();
        assert_ne!(after, during);
        assert_eq!(p.current_version(), Some(after));
        assert_eq!(p.asset.scope.app_id, 11);
    }

    #[test]
    fn w20_coder12_racing_scan_never_seals_previous_directory_version() {
        let f = Fixture::new();
        let before = f.verify().unwrap();
        let p = &f.publication;
        let cancel = AtomicBool::new(false);
        let mut scans = 0;
        let observed = p.verify_with(Instant::now() + RECHECK_LIMIT, &cancel, || {
            scans += 1;
            let answer = recording::owned_recording_asset(&f.root, 7, &f.a);
            if scans == 1 {
                private_bytes(&f.root.join(".assets-v1/.staged"), b"unpublished");
            }
            answer
        }).unwrap();
        assert_eq!(scans, 2);
        assert_ne!(observed, before);
        assert_eq!(p.current_version(), Some(observed));

        assert_eq!(p.verify_with(Instant::now() + RECHECK_LIMIT, &cancel, || {
            cancel.store(true, Ordering::Release);
            Some(p.asset.clone())
        }), None);
        assert_eq!(p.verify_with(Instant::now(), &AtomicBool::new(false), || {
            panic!("expired proof must not read files")
        }), None);
    }

    #[test]
    fn w20_coder12_ambiguous_path_or_immutable_replacement_revokes() {
        let f = Fixture::new();
        private_bytes(&f.root.join(".assets-v1/7-2.json"), &asset_json(&f.a, 2, 22, b"synthetic A"));
        assert!(f.publication.current_version().is_some());
        assert_eq!(f.verify(), None);

        let f = Fixture::new();
        let manifest = f.root.join(".assets-v1/7-1.json");
        std::fs::rename(&manifest, f.root.join("saved-manifest")).unwrap();
        private_bytes(&manifest, &asset_json(&f.a, 1, 11, b"synthetic A"));
        assert_eq!(f.publication.current_version(), None);

        let f = Fixture::new();
        std::fs::rename(&f.a, f.root.join("old-A")).unwrap();
        private_bytes(&f.a, b"synthetic A");
        assert_eq!(f.publication.current_version(), None);
    }

    #[test]
    fn m48r_player_exit_retires_painted_controls_before_root_reconciliation() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let view = Rect::from_min_size(pos2(0., 0.), vec2(480., 300.));
        let area = Rect::from_min_size(pos2(12., 24.), vec2(440., 220.));
        let back = Id::unique("retired player Back");
        let opener = Id::unique("exact gallery or trim opener");
        let top = Id::unique("root fallback");
        let button = Rect::from_min_size(pos2(322., 180.), vec2(100., 36.));
        let mut gallery = Gallery::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut preferred = Some(back);
        let input = || egui::RawInput { focused: true, screen_rect: Some(view), ..Default::default() };

        let mut out = ctx.run_ui(input(), |ui| {
            // Player Back is resolved after the current player's controls and
            // geometry have already been offered. Neither is the successor UI.
            ui.set_clip_rect(view);
            focus.begin(ui, None, false);
            focus.current = Some(back);
            focus.item(ui, back, button, area, Place::Page);
            let painter = ui.painter();
            painter.rect_filled(button, 0.0, Color32::WHITE);
            retire_player_surface(&mut focus, &mut preferred, painter, Some(area));
            restore_player_origin(&mut gallery, &mut focus, opener);
            assert!(!focus.end(&preferred.into_iter().collect::<Vec<_>>(), top));
            assert_eq!(focus.current, Some(opener));
            assert_eq!(gallery.pending_focus, Some(opener));
            assert!(!focus.exists(back));
            assert!(preferred.is_none());
        });
        let covered = out.shapes.last().is_some_and(|shape|
            shape.clip_rect == area && matches!(&shape.shape, egui::Shape::Rect(rect)
                if rect.rect == area && rect.fill == Color32::BLACK));
        textures.finish(&mut out);
        assert!(covered, "the retired controls must be covered in the return pass");

        let mut out = ctx.run_ui(input(), |ui| {
            ui.set_clip_rect(view);
            focus.begin(ui, None, false);
            focus.item(ui, opener, button, area, Place::Page);
            assert!(!focus.end(&[opener], top));
            assert_eq!(focus.current, Some(opener));
            assert!(!focus.exists(back));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w53_back_quarantine_discards_late_worker_on_real_egui_frames() {
        use std::sync::mpsc::sync_channel;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let repaint_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_repaints = Arc::clone(&repaint_count);
        ctx.set_request_repaint_callback(move |_| {
            observed_repaints.fetch_add(1, Ordering::Relaxed);
        });
        let rect = Rect::from_min_size(pos2(12.,20.),vec2(128.,44.));
        let area = Rect::from_min_size(pos2(0.,0.),vec2(480.,270.));
        for (trim,scale) in [(false,1.),(true,1.5)] {
            let (entered, started) = sync_channel(1);
            let (unblock, go) = sync_channel(1);
            let deadline=Instant::now()+Duration::from_secs(5);
            let cancelled = Arc::new(AtomicBool::new(false));
            let job=Recheck::spawn(deadline,&ctx,Arc::clone(&cancelled),move || {
                entered.send(()).unwrap(); go.recv_timeout(Duration::from_secs(5)).unwrap();
                (!trim).then_some(Version(1,0,0,0,0)) // stale success and stale error
            }).unwrap();
            started.recv_timeout(Duration::from_secs(5)).unwrap();
            let mut owned=Some(job);
            let q=Quarantine::new();
            let mut pointer=TimelinePointer::default();
            let mut returned=false;
            for key in [None,Some(egui::Key::Escape),Some(egui::Key::Enter)] {
                let mut input = egui::RawInput { focused:true,screen_rect:Some(area),..Default::default() };
                if let Some(key) = key {
                    input.events.push(egui::Event::Key { key, physical_key:None, pressed:true,
                        repeat:false,modifiers:Default::default() });
                }
                let mut out=ctx.run_ui(input,|ui| {
                    let b=ui.input(|i|i.key_pressed(egui::Key::Escape));
                    if !returned && player_back_action(&mut pointer,ui,rect,area,scale,99,trim,true,b,None) {
                        cancelled.store(true, Ordering::Release);
                        q.retire(RetiredWorkers {recheck:owned.take(),watcher:None});
                        returned=true;
                    }
                    if ui.input(|i|i.key_pressed(egui::Key::Enter)) {
                        assert!(returned);
                        assert_eq!(admit_visit(&q),Err(t!("Stopping playback…")));
                    }
                });
                textures.finish(&mut out);
            }
            assert!(returned && owned.is_none() && cancelled.load(Ordering::Acquire));
            // Drain the normal Back/return paint before letting the old
            // worker finish, so it cannot hide behind an already due frame.
            for _ in 0..3 {
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(area), ..Default::default()
                }, |_| {});
                textures.finish(&mut out);
            }
            repaint_count.store(0, Ordering::Relaxed);
            unblock.send(()).unwrap();
            while q.busy(RetiredWorkers::finished) && Instant::now()<deadline { std::thread::yield_now(); }
            assert_eq!(admit_visit(&q),Ok(()));
            assert_eq!(repaint_count.load(Ordering::Relaxed), 0,
                "a closed player's late proof completion must not request another frame");

            // A new visit can still receive both completed proof and a wake.
            let next_version = trim.then_some(Version(2, 0, 0, 0, 0));
            let next = Recheck::spawn(deadline, &ctx, Arc::new(AtomicBool::new(false)),
                move || next_version).unwrap();
            assert_eq!(next.job.join().unwrap(), next_version);
            assert_eq!(repaint_count.load(Ordering::Relaxed), 1,
                "a live successor must still repaint on a completed check");
        }
    }

    #[test]
    fn w53_back_frame_restores_tile_or_draft_while_entered_reproof_is_quarantined() {
        use std::sync::mpsc::sync_channel;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for (trim,scale) in [(false,1.0),(true,1.5)] {
            let fixture = Fixture::new();
            let origin = if trim { Id::new("synthetic-trim-preview") } else { steam_tile_id(3) };
            let mut gallery = Gallery::default();
            let mut focus = crate::bigpicture::focus::Focus::default();
            if trim {
                let meta=std::fs::symlink_metadata(&fixture.a).unwrap();
                let stamp=entry_stamp(fixture.a.file_name().unwrap(),&meta).unwrap();
                let draft=TrimModalState::open_bound(fixture.a.clone(),"fixture".into(),meta.len(),750,
                    clip_trim_action_id(),stamp).unwrap();
                gallery.begin_trim(&mut focus,draft);
                assert!(gallery.trim.as_mut().unwrap().place_cursor(375));
            }
            let before=gallery.trim.as_ref().map(|d|(d.draft_instance,d.range,d.cursor_ms));
            let cancelled=Arc::new(AtomicBool::new(false));
            let cancel=cancelled.clone();
            let (entered,inside)=sync_channel(1);
            let (unblock,resume)=sync_channel(1);
            let (late,observed)=sync_channel(1);
            let deadline=Instant::now()+Duration::from_secs(5);
            let publication=fixture.publication;
            let job=Recheck::spawn(deadline,&ctx,Arc::clone(&cancelled),move || {
                let result=publication.verify_with(deadline,&cancel,|| {
                    let candidate=recording::owned_recording_asset(&publication.root,publication.asset.scope.account,
                        &publication.asset.path);
                    entered.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(5)).unwrap();
                    if trim { None } else { candidate } // late failure or obsolete success
                });
                late.send(result).unwrap();
                result
            }).unwrap();
            let mut job=Some(job);
            inside.recv_timeout(Duration::from_secs(5)).unwrap();
            let gate=Quarantine::new();
            let screen=Rect::from_min_size(pos2(0.,0.),vec2(640.,400.));
            let button=Rect::from_min_size(pos2(18.,20.),vec2(100.,40.));
            let mut pointer=TimelinePointer::default();
            let mut returned=false;
            for back in [false,true] {
                let mut out=ctx.run_ui(egui::RawInput {focused:true,screen_rect:Some(screen),..Default::default()},|ui| {
                    if !returned && player_back_action(&mut pointer,ui,button,screen,scale,201,trim,true,back,None) {
                        cancelled.store(true,Ordering::Release);
                        restore_player_origin(&mut gallery,&mut focus,origin);
                        gate.retire(RetiredWorkers { recheck:job.take(), watcher:None });
                        returned=true;
                    }
                });
                textures.finish(&mut out);
            }
            assert!(returned && cancelled.load(Ordering::Acquire));
            assert_eq!(gallery.pending_focus,Some(origin)); assert_eq!(focus.current,Some(origin));
            assert_eq!(before,gallery.trim.as_ref().map(|d|(d.draft_instance,d.range,d.cursor_ms)));
            assert_eq!(admit_visit(&gate),Err(t!("Stopping playback…")));
            unblock.send(()).unwrap();
            assert_eq!(observed.recv_timeout(Duration::from_secs(5)).unwrap(),None);
            while gate.busy(RetiredWorkers::finished) && Instant::now()<deadline { std::thread::yield_now(); }
            assert_eq!(admit_visit(&gate),Ok(()));
        }
    }

    #[test]
    fn w52_media_reproof_same_name_replacement_and_failed_reopen_cannot_reuse_frame() {
        let f=Fixture::new();
        let original=f.verify().unwrap();
        let old=synthetic_local_frame(7,3,8,0.5);
        let mut retired=ProofRetirement::new(ProofTransport::Paused,old.pts_seconds,Some(old.decode_epoch)).unwrap();
        retired.seek_issued=true;
        // An unrelated index publication can refresh the same pinned content.
        private_bytes(&f.root.join(".assets-v1/.synthetic-stage"),b"unpublished");
        let refreshed=f.verify().unwrap();
        assert_ne!(original,refreshed);
        assert!(!retired.accepts(7,&old));
        assert!(retired.accepts(7,&synthetic_local_frame(7,4,9,0.5)));
        // Identical path, bytes and apparent name still replace the inode.
        std::fs::rename(&f.a,f.root.join("old-A")).unwrap();
        private_bytes(&f.a,b"synthetic A");
        assert_eq!(f.publication.current_version(),None);
        assert_eq!(f.verify(),None);
        // A fresh attempt has a different playback ticket, not this old
        // upload, even if its filename/range and sequence numbers repeat.
        assert!(!retired.accepts(8,&old));
        assert!(!retired.accepts(7,&synthetic_local_frame(8,4,9,0.5)));
        let deadline=Instant::now();
        assert_eq!(proof_before_deadline(deadline,deadline), Err(PlaybackNotice::CheckTimedOut));
    }

    #[test]
    fn w20_coder12_index_and_ancestor_identity_are_not_retryable_versions() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        std::fs::set_permissions(f.root.join(".assets-v1"), std::fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(f.publication.current_version(), None);

        let f = Fixture::new();
        let old = std::fs::metadata(&f.root).unwrap().mode();
        std::fs::set_permissions(&f.root, std::fs::Permissions::from_mode((old & 0o777) ^ 0o040)).unwrap();
        assert_eq!(f.publication.current_version(), None);

        let f = Fixture::new();
        let index = f.root.join(".assets-v1");
        let retired = f.root.join("retired-index");
        std::fs::rename(&index, &retired).unwrap();
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&index).unwrap();
        std::fs::rename(retired.join("7-1.json"), index.join("7-1.json")).unwrap();
        assert_eq!(f.publication.current_version(), None);
    }

    #[test]
    fn w20_coder12_login_reset_retires_same_owner_in_new_session() {
        use client::Event;
        let mut state = client::State::default();
        let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        state.apply(&login);
        let bound = Login::capture(&state);
        assert!(bound.matches(&state));
        state.apply(&Event::LoggedOut { reason: "fixture".into() });
        state.apply(&login);
        assert_eq!(state.steam_id, 7);
        assert!(!bound.matches(&state));
    }


    #[test]
    fn m56c_last_tick_switch_cancel_retains_only_exact_navigation() {
        use SelectionStep::*;
        // Numeric metadata only. The synthetic IDs and names below are not
        // files or media reads, and there is no decoder/export/save worker.
        let axis = Rect::from_min_max(pos2(20.0, 6.0), pos2(420.0, 26.0));
        let geometry = TimelineGeometry::new(axis, axis, 1.42, 1.5).unwrap();
        let idle = TimelinePointerSample { live: true, ..Default::default() };
        let old_contact = Some((egui::TouchDeviceId(4), egui::TouchId(6)));
        let new_contact = Some((egui::TouchDeviceId(4), egui::TouchId(7)));
        let press = |contact| TimelinePointerSample {
            pressed: true, down: true, captured_press: true, drag_x: Some(axis.right()),
            touch: contact, touch_start: true, ..idle
        };
        let hold = |contact| TimelinePointerSample {
            down: true, drag_x: Some(axis.right()), touch: contact, ..idle
        };
        let release = |contact| TimelinePointerSample {
            released_x: Some(axis.right()), touch: contact, touch_end: true, ..idle
        };
        for (start_a, start_b, length) in [(17_u64, 9000_u64, 1423_u64),
            (29_999, 9_999, 1), (1, 123_456, 250)]
        {
            let range_a = ClipTrimRangeMs { start_ms: start_a, end_ms: start_a + length };
            let range_b = ClipTrimRangeMs { start_ms: start_b, end_ms: start_b + length };
            let start_us_a = start_a * 1000;
            let end_us_a = range_a.end_ms * 1000;
            let start_us_b = start_b * 1000;
            let end_us_b = range_b.end_ms * 1000;
            let sec = |us: u64| us as f64 / 1e6;
            let a = FrameProof { ticket: 41, decode_epoch: 8, verified: Version(1, 2, 3, 4, 5) };
            let b = FrameProof { ticket: 42, verified: Version(1, 2, 3, 4, 6), ..a };
            let a2 = FrameProof { ticket: 43, ..a };
            let mut tail = None;
            let pts_a = sec(end_us_a - 400);
            let terminal_a = sec(end_us_a - 200);
            assert_eq!(selection_step(range_a, a.ticket, terminal_a, true,
                Some((a.ticket, pts_a)), true, true), HoldEnd);
            let rail_a = selection_readback(&mut tail, a.verified, range_a, pts_a, Some(terminal_a)).unwrap();
            let view = |proof, rail: RailRange, transport| RailView {
                proof, geometry, duration_bits: rail.duration.to_bits(),
                seek_window: Some(SeekWindow::new(transport, sec(length * 1000), Some(rail))),
            };
            let va = view(a, rail_a, ButtonIntent::Replay);
            let mut pointer = TimelinePointer::default();
            pointer.observe(1, Some(va), idle);
            assert!(pointer.observe(2, Some(va), press(old_contact)).started);
            let held = pointer.observe(3, Some(va), hold(old_contact));
            assert_eq!(held.preview_x, Some(axis.right()));
            assert_eq!(held.committed_x, None, "dragging does not commit a seek");
            let draft = RailDraft { view: va, input: RailInput::Pointer, target: rail_a.duration };
            let (to_a, resume) = selection_position_request(
                PlaybackAction::Seek(rail_a.duration), ButtonIntent::Replay, rail_a).unwrap();
            assert!(!resume);
            assert_eq!((selection_seek_target(range_a, to_a).unwrap() * 1e6).round() as u64,
                end_us_a - 201);
            assert_eq!((rail_a.position * 1e6).round() as u64, end_us_a - start_us_a - 400);
            // The trim owner keeps its last committed cursor, not the held
            // end preview. The parent drain primitive is the real B-drag path.
            assert!(pointer.cancel_held());
            assert_eq!(player_exit(Some(PlaybackAction::Back), Some(PlaybackNotice::DecodeFailed)),
                Some(PlayerExit::Back));
            assert!(draft.current(None).is_none());

            // The same length, another absolute interval, and a newly proven
            // picture. No old terminal, draft or touch release is admissible.
            let pts_b = sec(start_us_b + 101);
            let rb = selection_readback(&mut tail, b.verified, range_b, pts_b, None).unwrap();
            assert!(tail.is_none());
            assert_eq!((rb.position * 1e6).round() as u64, 101);
            assert_eq!((rb.duration * 1e6).round() as u64, length * 1000);
            assert_eq!(selection_step(range_b, b.ticket, sec(end_us_b), true,
                Some((a.ticket, pts_b)), true, true), Close);
            let vb = view(b, rb, ButtonIntent::Play);
            assert!(draft.current(Some(vb)).is_none());
            assert!(!PlaybackAction::Seek(draft.target).receipt_current(Some(a), Some(b),
                va.seek_window.unwrap(), vb.seek_window));
            let observed = pointer.observe(4, Some(vb), hold(old_contact));
            assert!(observed.blocking && observed.preview_x.is_none());
            assert_eq!(pointer.observe(5, Some(vb), release(old_contact)).committed_x, None);
            assert_eq!(pointer.observe(5, Some(vb), release(old_contact)).committed_x, None);

            // Fresh B end release is a legitimate position, never EOF or a
            // new trim endpoint. A same-frame duplicate cannot be committed.
            assert!(pointer.observe(6, Some(vb), press(new_contact)).started);
            let x = pointer.observe(7, Some(vb), release(new_contact)).committed_x.unwrap();
            let action = PlaybackAction::Seek(rb.pointer_target(axis, x).unwrap());
            assert!(action.receipt_current(Some(b), Some(b), vb.seek_window.unwrap(), vb.seek_window));
            let (request, resume) = selection_position_request(action, ButtonIntent::Play, rb).unwrap();
            assert!(!resume);
            assert_eq!((selection_seek_target(range_b, request).unwrap() * 1e6).round() as u64, end_us_b-1);
            assert!(!selection_frame_allowed(range_b, b.ticket, b.ticket, true, sec(end_us_b)));
            assert_eq!(pointer.observe(7, Some(vb), release(new_contact)).committed_x, None);
            assert_eq!((rb.position * 1e6).round() as u64, 101);
            assert_eq!(range_b.duration_ms(), length);
            assert_eq!(trim_scrub_window(range_b.end_ms, range_b.end_ms),
                Some((ClipTrimRangeMs { start_ms: range_b.end_ms-1, end_ms: range_b.end_ms }, true)));
            assert!(trim_scrub_window(range_b.end_ms+1, range_b.end_ms).is_none());

            // Reopening A with an identical source identity is still a new
            // session ticket. B's release does not authorize A2.
            let reopened = selection_readback(&mut tail, a2.verified, range_a,
                sec(start_us_a + 101), None).unwrap();
            let va2 = view(a2, reopened, ButtonIntent::Play);
            assert!(!action.receipt_current(Some(b), Some(a2), vb.seek_window.unwrap(), va2.seek_window));
            assert!(!action.receipt_current(Some(FrameProof { ticket:a.ticket, ..a2 }), Some(a2),
                va2.seek_window.unwrap(), va2.seek_window), "identical-source A2 needs its own ticket even at the same window");
            assert!(!PlaybackAction::Seek(draft.target).receipt_current(Some(a), Some(a2),
                va.seek_window.unwrap(), va2.seek_window));
            assert_eq!(pointer.observe(8, Some(va2), release(new_contact)).committed_x, None);
            assert_eq!(range_a.duration_ms(), length);
            assert_eq!((reopened.position * 1e6).round() as u64, 101);
        }

        // Navigation is identity-based: retain the old opener only when the
        // original owner/app/visit/source stamp still matches, never select a
        // replacement at the same name or the adjacent clip on cancel.
        let scope = (7, 11, PathBuf::from("D:/synthetic-only-m56c"));
        let path = scope.2.join("a");
        let other = scope.2.join("b");
        let stamp = FileStamp(1,2,3,4,5,(6,7));
        let replacement = FileStamp(1,2,3,4,5,(6,8));
        let anchor = MediaAssetReturn { scope: scope.clone(), path: path.clone(), stamp,
            login: 13, visit: 17, index: 1, offset: 42.0, anchor_fraction: Some(0.25),
            policy: super::super::MediaAssetReturnPolicy::ExactRecording };
        assert!(matching_player_return(&anchor, &scope, 13, 17, &path, stamp));
        assert!(!matching_player_return(&anchor, &scope, 13, 17, &other, stamp));
        assert!(!matching_player_return(&anchor, &scope, 13, 17, &path, replacement));
        assert!(!matching_player_return(&anchor, &scope, 13, 18, &path, stamp));
        let resolve = |rows| media_asset_return_index_with_policy(&anchor.path, anchor.stamp,
            anchor.index, anchor.policy, rows);
        assert_eq!(resolve(vec![(0, other.clone(), stamp), (3, path.clone(), stamp)]), Some(3));
        assert_eq!(resolve(vec![(0, other, stamp), (1, path, replacement)]), None);
        assert_eq!((anchor.index, anchor.offset, anchor.anchor_fraction), (1, 42.0, Some(0.25)));

        // A synthetic metadata stamp from the actual serde schema. No file
        // is opened, hashed, created or probed; only the exact draft key is
        // compared. The Unix change witness is included for the real target.
        let source_stamp: recording::TrimSourceStamp = serde_json::from_value(serde_json::json!({
            "len": 1200_u64, "modified": {"secs_since_epoch": 14_u64, "nanos_since_epoch": 7_u32},
            "unix": [1, 2, 14, 7],
        })).unwrap();
        let key = TrimReviewKey {
            source: scope.2.join("a"), stamp: source_stamp,
            range: ClipTrimRangeMs {start_ms:17,end_ms:1440}, total:2000, header_ms:Some(2000),
        };
        let preview = SelectionPreview { key: key.clone(), launch_epoch: 13, draft_instance: 19 };
        let edited = TrimReviewKey { range: ClipTrimRangeMs {start_ms:18,end_ms:1440}, ..key.clone() };
        let other_key = TrimReviewKey { source: scope.2.join("b"), ..key.clone() };
        assert!(preview.owns_draft(Some((19,&key))));
        assert!(preview.matches(Some((19,&key)),13,||true));
        assert!(!preview.owns_draft(Some((19,&edited))));
        assert!(!preview.owns_draft(Some((19,&other_key))));
        assert!(!preview.owns_draft(Some((20,&key))), "same asset reopened is a different draft");
        assert!(!preview.matches(Some((20,&key)),13,||panic!("retired draft must not check a real source")));
        assert!(!preview.matches(Some((19,&other_key)),13,||panic!("replacement must not be checked")));
        assert!(!preview.matches(Some((19,&key)),14,||panic!("retired login must not check a source")));
        assert_eq!((key.range.start_ms,key.range.end_ms), (17,1440));

    }
}
