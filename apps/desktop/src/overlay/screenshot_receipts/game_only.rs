//! Single immutable frame from the authenticated managed game producer.
//! No output capture, temporary files or secondary consumer.
use super::PNG_MAGIC;
use i18n::t;
use image::ImageEncoder;
use std::io::{self, Write};

const XR24: u32 = u32::from_le_bytes(*b"XR24");
const AR24: u32 = u32::from_le_bytes(*b"AR24");
// The private Sway producer attests a normal surface transform, no viewport
// crop/scale, and copies B8G8R8A8 rows tightly. These are buffer dimensions,
// not output coordinates; do not rotate or crop by physical output geometry.
const MAX_WIDTH: u32 = 3840;
const MAX_HEIGHT: u32 = 2160;
const MAX_RAW: usize = MAX_WIDTH as usize * MAX_HEIGHT as usize * 4;
const MAX_PNG: usize = MAX_RAW + 1024 * 1024;

// Only these fixed, localized reasons cross the worker/UI boundary. Keep
// internal IO/image errors private; the underlying producer often returns the
// same error for revoked, occupied and unavailable state, so do not guess.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GameShotFailure {
    PermissionExpired,
    FrameExpired,
    TimedOut,
    BusyOrUnavailable,
    FrameUnavailable,
    InvalidFormat,
    EncodingFailed,
    ReadFailed,
    AllocationFailed,
}

impl GameShotFailure {
    fn message(self) -> String {
        match self {
            Self::PermissionExpired => t!("Game screenshot permission missing or expired."),
            Self::FrameExpired => t!("Game frame is no longer current."),
            Self::TimedOut => t!("Game screenshot timed out."),
            Self::BusyOrUnavailable => t!("Game frame unavailable or recording busy."),
            Self::FrameUnavailable => t!("Game frame unavailable."),
            Self::InvalidFormat => t!("Unsupported or invalid game frame."),
            Self::EncodingFailed => t!("Could not encode the game screenshot."),
            Self::ReadFailed => t!("Could not read the game frame."),
            Self::AllocationFailed => t!("Not enough memory for the game screenshot."),
        }.to_owned()
    }

    fn io_notice(self, _detail: io::Error) -> String {
        // An IO error may contain a path, descriptor or other private data.
        // Only the operation's known class is allowed into the toast.
        self.message()
    }
}

fn frame_len(width: u32, height: u32, stride: u32, format: u32) -> Result<usize, GameShotFailure> {
    if !cfg!(target_endian = "little")
        || width == 0 || height == 0 || width > MAX_WIDTH || height > MAX_HEIGHT
        || !matches!(format, XR24 | AR24)
        || width.checked_mul(4) != Some(stride)
    {
        return Err(GameShotFailure::InvalidFormat);
    }
    (stride as usize).checked_mul(height as usize)
        .filter(|&len| len <= MAX_RAW)
        .ok_or(GameShotFailure::InvalidFormat)
}

struct BoundedPng {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for BoundedPng {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.bytes.len().checked_add(buf.len()).is_none_or(|n| n > self.limit) {
            return Err(io::Error::other("game PNG size exceeds limit"));
        }
        let needed = self.bytes.len() + buf.len();
        if needed > self.bytes.capacity() {
            let capacity = self.bytes.capacity().saturating_mul(2).max(needed)
                .min(self.limit);
            self.bytes.try_reserve_exact(capacity - self.bytes.len())
                .map_err(|_| io::Error::other("game PNG allocation failed"))?;
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

fn encode_game_png(
    mut raw: Vec<u8>, width: u32, height: u32, stride: u32, format: u32,
) -> Result<Vec<u8>, GameShotFailure> {
    if raw.len() != frame_len(width, height, stride, format)? {
        return Err(GameShotFailure::InvalidFormat);
    }
    // XR24's unused byte is not alpha. AR24's nonopaque samples cannot be
    // proven straight-alpha by this producer; fail closed instead of
    // inventing a backdrop or silently misrepresenting translucent pixels.
    for pixel in raw.chunks_exact_mut(4) {
        if format == AR24 && pixel[3] != 255 {
            return Err(GameShotFailure::InvalidFormat);
        }
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    let mut out = BoundedPng { bytes: Vec::new(), limit: MAX_PNG };
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(&raw, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|_| GameShotFailure::EncodingFailed)?;
    if !out.bytes.starts_with(PNG_MAGIC) {
        return Err(GameShotFailure::EncodingFailed);
    }
    Ok(out.bytes)
}

fn fresh_frame(now_ns: u64, pts_ns: u64) -> bool {
    pts_ns != 0 && now_ns.checked_sub(pts_ns).is_some_and(|age| age <= 150_000_000)
}


// The immutable descriptor is borrowed only after the admitted frame's
// timestamp and exact tight layout are checked. Keep the same permission
// and producer liveness checks around every expensive/read boundary.
fn read_game_png(
    now_ns: u64, pts_ns: u64, width: u32, height: u32, stride: u32, format: u32,
    descriptor_len: impl FnOnce() -> io::Result<u64>,
    read: impl FnOnce(&mut [u8]) -> io::Result<()>,
    allowed: &dyn Fn() -> bool,
    live: &dyn Fn() -> bool,
) -> Result<Vec<u8>, GameShotFailure> {
    if !fresh_frame(now_ns, pts_ns) {
        return Err(GameShotFailure::FrameExpired);
    }
    let bytes = frame_len(width, height, stride, format)?;
    if descriptor_len().map_err(|_| GameShotFailure::InvalidFormat)? != bytes as u64 {
        return Err(GameShotFailure::InvalidFormat);
    }
    let mut raw = Vec::new();
    raw.try_reserve_exact(bytes).map_err(|_| GameShotFailure::AllocationFailed)?;
    raw.resize(bytes, 0);
    let current = || {
        if !allowed() { return Err(GameShotFailure::PermissionExpired); }
        if !live() { return Err(GameShotFailure::FrameExpired); }
        Ok(())
    };
    current()?;
    read(&mut raw).map_err(|_| GameShotFailure::ReadFailed)?;
    current()?;
    let png = encode_game_png(raw, width, height, stride, format)?;
    current()?;
    Ok(png)
}


// A frame returned by the bounded wait can be ready when the deadline is
// reached. Its own PTS is still checked before any read, and a revoked surface
// takes precedence over every wait result (including a producer error).
fn game_only_wait_outcome(
    result: io::Result<bool>,
    live: bool,
    deadline_reached: bool,
) -> Result<bool, GameShotFailure> {
    if !live {
        return Err(GameShotFailure::FrameExpired);
    }
    match result {
        Ok(true) => Ok(true),
        Ok(false) if deadline_reached => Err(GameShotFailure::TimedOut),
        Ok(false) => Ok(false),
        Err(_) => Err(GameShotFailure::FrameUnavailable),
    }
}

// Retain the actual one-shot surface lease, never another frame or FD clone.
// The encoded PNG can be moved into bounded preparation; the same compositor
// authority still owns each final storage predicate until the publisher returns.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(in crate::overlay) struct CapturedGameShot {
    png: Option<Vec<u8>>,
    snapshot: crate::odin_sway::game_capture::GameSnapshot,
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl CapturedGameShot {
    pub(in crate::overlay) fn take_png(&mut self) -> Option<Vec<u8>> {
        if !self.is_live() { return None; }
        self.png.take()
    }
    pub(in crate::overlay) fn is_live(&self) -> bool { self.snapshot.is_live() }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn capture(
    scope: &crate::bigpicture::system::recording::RecordingScope,
    allowed: &dyn Fn() -> bool,
) -> Result<CapturedGameShot, String> {
    use crate::odin_sway::game_capture::open_game_snapshot_frames;
    use std::{os::unix::fs::FileExt, time::{Duration, Instant}};

    let still_allowed = || client::ingame::parent_screenshot_allowed() && allowed();
    let current = || {
        if still_allowed() {
            Ok(())
        } else {
            Err(GameShotFailure::PermissionExpired.message())
        }
    };
    current()?;
    let mut snapshot = open_game_snapshot_frames(scope)
        .map_err(|err| GameShotFailure::BusyOrUnavailable.io_notice(err))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        current()?;
        if !snapshot.is_live() {
            return Err(GameShotFailure::FrameExpired.message());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return Err(GameShotFailure::TimedOut.message()); }
        let waited = snapshot.wait_frame(remaining.min(Duration::from_millis(20)));
        // A failed wait cannot yield a frame; classify a revoked producer as
        // expired even when the independent route permission also changed.
        if waited.is_ok() {
            current()?;
        }
        if game_only_wait_outcome(waited, snapshot.is_live(), Instant::now() >= deadline)
            .map_err(GameShotFailure::message)?
        {
            break;
        }
    }

    current()?;
    if !snapshot.is_live() { return Err(GameShotFailure::FrameExpired.message()); }
    let frame = snapshot.frame().ok_or_else(|| GameShotFailure::FrameUnavailable.message())?;
    // Same monotonic timestamp domain as the verified recording input.
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: writable timespec, supported CLOCK_MONOTONIC.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0
        || now.tv_sec < 0 || !(0..1_000_000_000).contains(&now.tv_nsec)
    {
        return Err(GameShotFailure::FrameUnavailable.message());
    }
    let ns = (now.tv_sec as u64).checked_mul(1_000_000_000)
        .and_then(|s| s.checked_add(now.tv_nsec as u64))
        .ok_or_else(|| GameShotFailure::FrameUnavailable.message())?;
    // Borrow the exact already-admitted immutable descriptor; the shared
    // reader validates PTS, metadata and all pre/post read/encode fences.
    let png = read_game_png(
        ns, frame.pts_ns, frame.width, frame.height, frame.stride, frame.format,
        || frame.file().metadata().map(|meta| meta.len()),
        |raw| frame.file().read_exact_at(raw, 0),
        &still_allowed, &|| snapshot.is_live(),
    ).map_err(GameShotFailure::message)?;
    // Keep the original snapshot alive while the local publisher seals the
    // same ROOT ticket. Dropping afterwards cancels before releasing the
    // held frame; never reopen or ask for a second frame on a changed surface.
    Ok(CapturedGameShot { png: Some(png), snapshot })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w53_game_only_ready_frame_at_deadline_and_revoked_wait_classification() {
        use GameShotFailure::{FrameExpired, FrameUnavailable, TimedOut};
        let failed = || Err(io::Error::other("synthetic private frame failure"));

        assert_eq!(game_only_wait_outcome(Ok(true), true, true), Ok(true));
        assert_eq!(game_only_wait_outcome(Ok(true), false, true), Err(FrameExpired));
        assert_eq!(game_only_wait_outcome(Ok(false), false, true), Err(FrameExpired));
        assert_eq!(game_only_wait_outcome(failed(), false, false), Err(FrameExpired));
        assert_eq!(game_only_wait_outcome(failed(), false, true), Err(FrameExpired));
        assert_eq!(game_only_wait_outcome(failed(), true, true), Err(FrameUnavailable));
        assert_eq!(game_only_wait_outcome(Ok(false), true, true), Err(TimedOut));
        assert_eq!(game_only_wait_outcome(Ok(false), true, false), Ok(false));
        assert!(fresh_frame(1_150_000_000, 1_000_000_000));
        assert!(!fresh_frame(1_150_000_001, 1_000_000_000));
    }

    #[test]
    fn w50_game_only_failure_notices_use_fixed_localized_classes_and_discard_details() {
        let cases = [
            (GameShotFailure::PermissionExpired, t!("Game screenshot permission missing or expired.")),
            (GameShotFailure::FrameExpired, t!("Game frame is no longer current.")),
            (GameShotFailure::TimedOut, t!("Game screenshot timed out.")),
            (GameShotFailure::BusyOrUnavailable, t!("Game frame unavailable or recording busy.")),
            (GameShotFailure::FrameUnavailable, t!("Game frame unavailable.")),
            (GameShotFailure::InvalidFormat, t!("Unsupported or invalid game frame.")),
            (GameShotFailure::EncodingFailed, t!("Could not encode the game screenshot.")),
            (GameShotFailure::ReadFailed, t!("Could not read the game frame.")),
            (GameShotFailure::AllocationFailed, t!("Not enough memory for the game screenshot.")),
        ];
        let mut messages = std::collections::BTreeSet::new();
        for (failure, expected) in cases {
            let detail = io::Error::other("synthetic-private-descriptor /fixture/private/debug");
            let actual = failure.io_notice(detail);
            assert_eq!(actual, expected);
            assert!(!actual.contains("synthetic-private-descriptor"));
            assert!(!actual.contains("/fixture/private/debug"));
            assert!(messages.insert(actual), "distinct failure classes must stay distinguishable");
        }
        assert_eq!(frame_len(1, 1, 8, XR24), Err(GameShotFailure::InvalidFormat));
        assert_eq!(encode_game_png(vec![0; 3], 1, 1, 4, XR24), Err(GameShotFailure::InvalidFormat));
        assert_eq!(encode_game_png(vec![0; 4], 1, 1, 4, AR24), Err(GameShotFailure::InvalidFormat));
    }

    #[test]
    fn w50_game_only_png_preserves_buffer_rows_channels_and_unused_x() {
        let bgra = vec![3,2,1,0, 6,5,4,42, 9,8,7,255, 12,11,10,7];
        let png = encode_game_png(bgra, 2, 2, 8, XR24).unwrap();
        let rgba = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .unwrap().to_rgba8();
        assert_eq!(rgba.dimensions(), (2,2));
        assert_eq!(rgba.into_raw(), vec![1,2,3,255, 4,5,6,255, 7,8,9,255, 10,11,12,255]);
        assert!(encode_game_png(vec![3,2,1,255],1,1,4,AR24).is_ok());
        assert!(encode_game_png(vec![3,2,1,254],1,1,4,AR24).is_err());
    }
    #[test]
    fn w50_game_only_frame_time_rejects_future_stale_or_unknown() {
        assert!(fresh_frame(1_150_000_000,1_000_000_000));
        assert!(!fresh_frame(1_150_000_001,1_000_000_000));
        assert!(!fresh_frame(1_000_000_000,1_000_000_001));
        assert!(!fresh_frame(0,0));
    }
    #[test]
    fn w50_game_only_png_rejects_unproved_geometry_size_format_and_alpha() {
        for (w,h,stride,format) in [
            (0,1,0,XR24),(1,0,4,XR24),(1,1,8,XR24),
            (2,1,4,XR24),(3841,1,15364,XR24),(1,2161,4,XR24),
            (u32::MAX,1,u32::MAX,XR24),(1,1,4,0),
        ] {
            assert!(frame_len(w,h,stride,format).is_err());
        }
        assert_eq!(frame_len(MAX_WIDTH, MAX_HEIGHT, MAX_WIDTH*4, XR24).unwrap(), MAX_RAW);
        assert!(encode_game_png(vec![0;3],1,1,4,XR24).is_err());
        assert!(encode_game_png(vec![0;5],1,1,4,XR24).is_err());
        assert!(encode_game_png(vec![0;4],1,1,4,AR24).is_err());
        let mut out = BoundedPng { bytes:Vec::new(), limit:5 };
        out.write_all(&[1,2,3]).unwrap();
        assert!(out.write_all(&[4,5,6]).is_err());
        assert_eq!(out.bytes, vec![1,2,3]);
    }

    #[test]
    fn m55n_game_frame_read_failure_old_size_and_new_foreground_recover() {
        use std::cell::Cell;
        use GameShotFailure::*;
        let now = 1_200_000_000;
        // A different extent with the same number of pixels is not a
        // transport identity. The native producer checks epoch and extent
        // before this consumer; this test checks the admitted metadata,
        // exact descriptor extent, original pixel rows, and read fences.
        let reads = Cell::new(0);
        let meta = Cell::new(0);
        let raw = [3,2,1,0, 6,5,4,42, 9,8,7,255, 12,11,10,7];
        let len = || { meta.set(meta.get()+1); Ok(16) };
        let input = |buf: &mut [u8]| {
            reads.set(reads.get()+1);
            if buf.len() != raw.len() { return Err(io::Error::from(io::ErrorKind::UnexpectedEof)); }
            buf.copy_from_slice(&raw);
            Ok(())
        };
        // Old timestamp must fail before inspecting or reading the descriptor,
        // even if the new foreground happens to offer the same byte count.
        assert_eq!(read_game_png(now, now-150_000_001, 2,2,8,XR24,len,input,&||true,&||true),
            Err(FrameExpired));
        assert_eq!((meta.get(),reads.get()),(0,0));
        // Former 2x2 descriptor is not the new 3x2 buffer.
        assert_eq!(read_game_png(now,now,3,2,12,XR24,len,input,&||true,&||true),Err(InvalidFormat));
        assert_eq!((meta.get(),reads.get()),(1,0));
        assert_eq!(read_game_png(now,now,2,2,12,XR24,len,input,&||true,&||true),Err(InvalidFormat));
        assert_eq!((meta.get(),reads.get()),(1,0));
        assert_eq!(read_game_png(now,now,2,2,8,XR24,
            || Err(io::Error::other("synthetic private descriptor")),input,&||true,&||true),
            Err(InvalidFormat));
        assert_eq!(reads.get(),0);
        assert_eq!(read_game_png(now,now,2,2,8,XR24,len,
            |_| Err(io::Error::other("synthetic private read failure")),&||true,&||true),Err(ReadFailed));
        assert!(!ReadFailed.message().contains("synthetic private"));

        // Revocation at each actual consumer boundary must not produce a
        // success or substitute another frame. Permission and frame loss
        // remain distinct; no retry is implicit.
        for boundary in 0..3 {
            let n = Cell::new(0);
            let alive = || { let k=n.get(); n.set(k+1); k<boundary };
            let before = reads.get();
            assert_eq!(read_game_png(now,now,2,2,8,XR24,len,input,&||true,&alive),Err(FrameExpired));
            assert_eq!(n.get(),boundary+1);
            assert_eq!(reads.get()-before,usize::from(boundary>0));
            let n = Cell::new(0);
            let permitted = || { let k=n.get(); n.set(k+1); k<boundary };
            let before = reads.get();
            assert_eq!(read_game_png(now,now,2,2,8,XR24,len,input,&permitted,&||true),Err(PermissionExpired));
            assert_eq!(n.get(),boundary+1);
            assert_eq!(reads.get()-before,usize::from(boundary>0));
        }
        assert_eq!(read_game_png(now,now,2,2,8,AR24,len,input,&||true,&||true),Err(InvalidFormat));

        // A deliberately new request for a different admitted extent uses
        // only its own bytes and exact dimensions, not the old frame.
        let png = read_game_png(now+1, now+1, 4,1,16,XR24,len,input,&||true,&||true).unwrap();
        let image = image::load_from_memory_with_format(&png,image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(image.dimensions(),(4,1));
        assert_eq!(image.into_raw(),vec![1,2,3,255,4,5,6,255,7,8,9,255,10,11,12,255]);
        let png2 = read_game_png(now+2,now+2,1,2,4,AR24,||Ok(8),|out|{
            out.copy_from_slice(&[90,80,70,255,60,50,40,255]); Ok(())
        },&||true,&||true).unwrap();
        let image = image::load_from_memory_with_format(&png2,image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(image.dimensions(),(1,2));
        assert_eq!(image.into_raw(),vec![70,80,90,255,40,50,60,255]);
        assert_ne!(png,png2);
    }


    #[test]
    fn m55n_game_only_error_receipt_does_not_become_new_game_success() {
        use std::time::{Duration, Instant};
        use super::super::{CaptureKey, CaptureWorker, ReceiptOutcome, ScreenshotReceipt,
            UploadDisposition, format_receipt_summary};
        use crate::overlay::shot_route::{CommitFailure, Identity};
        let now = Instant::now();
        let old_key = CaptureKey::for_game(17, 13, Some((17,now))).unwrap();
        let new_key = CaptureKey::for_game(18, 13, Some((18,now+Duration::from_millis(1)))).unwrap();
        let steam = 76_561_197_960_265_728u64+13;
        let id = Identity{owner:steam,login:1,app:17,revision:2,login_generation:3,
            game_instance:4,include_ui:false};
        assert!(old_key.native_receipt_context(id,steam,1,3,true,false,Some(17),2,4));
        assert!(!old_key.native_receipt_context(id,steam,1,3,true,false,Some(18),5,6));
        assert!(!new_key.native_receipt_context(id,steam,1,3,true,false,Some(18),5,6));

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-created").join("fixture-failed.png");
        let write_error = CommitFailure::Publish.discard_detail(std::fs::write(&missing, b"synthetic fixture")).unwrap_err();
        assert!(!missing.exists() && super::super::PersistedShot::observe(missing).is_none());
        let mut texts = std::collections::BTreeSet::new();
        for reason in [GameShotFailure::FrameExpired.message(),
            GameShotFailure::InvalidFormat.message(), GameShotFailure::ReadFailed.message(),
            write_error.message(), GameShotFailure::TimedOut.message()] {
            let (mut worker, tx) = CaptureWorker::new(old_key, now);
            tx.send(Err(reason.clone())).unwrap();
            let received = worker.poll_allowed(true, now).unwrap().unwrap_err();
            assert_eq!(received, reason);
            assert!(worker.poll_allowed(true, now).is_none());
            let receipt = ScreenshotReceipt { app_id:17, account_id:13,
                outcome:ReceiptOutcome::Failed{reason:received}, upload:UploadDisposition::LocalOnly };
            let (text, is_error) = format_receipt_summary(&receipt).unwrap();
            assert!(is_error && texts.insert(text));
            assert!(!old_key.is_current(13,Some((18,now+Duration::from_millis(1)))));
        }
        let unknown = ScreenshotReceipt { app_id:18,account_id:13,
            outcome:ReceiptOutcome::Saved{path:None},upload:UploadDisposition::LocalOnly };
        assert!(format_receipt_summary(&unknown).is_none());
        // Successful new request uses bytes encoded only from its own fixture,
        // materialized into an isolated temporary file, never actual media.
        let png = read_game_png(2,2,1,1,4,AR24,||Ok(4),|raw|{
            raw.copy_from_slice(&[30,20,10,255]); Ok(())
        },&||true,&||true).unwrap();
        let path = dir.path().join("fixture-new.png");
        std::fs::write(&path,&png).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(),png);
        assert!(super::super::PersistedShot::observe(path.clone()).is_some());
        let (mut worker,tx)=CaptureWorker::new(new_key,now);
        tx.send(Ok(path.clone())).unwrap();
        let saved=worker.poll_allowed(true,now).unwrap().unwrap();
        let receipt=ScreenshotReceipt{app_id:18,account_id:13,outcome:ReceiptOutcome::Saved{path:Some(saved)},
            upload:UploadDisposition::LocalOnly};
        let (_,is_error)=format_receipt_summary(&receipt).unwrap();
        assert!(!is_error);
        assert!(worker.poll_allowed(true,now).is_none());
        assert!(new_key.is_current(13,Some((18,now+Duration::from_millis(1)))));
        let (mut revoked, tx)=CaptureWorker::new(old_key,now);
        tx.send(Ok(path.clone())).unwrap();
        assert!(revoked.poll_allowed(false,now).is_none());
        assert!(revoked.poll_allowed(true,now).is_none());
    }

}
