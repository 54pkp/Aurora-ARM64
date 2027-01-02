//! Steam Game Recording backend (SGM-08).
//!
//! Provides local-only manual and background ring-buffer game clip recording on
//! Linux Wayland/Sway (owner-authorized game surface only) and local
//! `ffmpeg` clip trimming. All configuration lives under
//! `$XDG_CONFIG_HOME/aurora/recording.json` and all media clips live strictly
//! under `$XDG_DATA_HOME/aurora/recordings/`. Never reads or mutates any Steam
//! directory or VDF file.

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "recording_screencopy.rs"]
mod screencopy;

mod job_control;
pub(crate) use job_control::SaveJobPhase;
use job_control::{SaveJobControl, USER_CANCELLED};
/// Exact trusted worker terminal category shared with the UI receipt reducer.
pub(crate) const SAVE_JOB_CANCELLED: &str = USER_CANCELLED;
// Private-to-the-application receipt tags; unlike replay or raw IO text they
// only originate in a started manual capture's failed, scoped PCM feed.
pub(crate) const MANUAL_PCM_OUTPUT_CHANGED: &str = "Manual capture: verified game audio output changed";
pub(crate) const MANUAL_PCM_MUTED: &str = "Manual capture: verified game audio muted";
pub(crate) const MANUAL_PCM_FAILED: &str = "Manual capture: game audio recording failed";
pub(crate) const MANUAL_SOURCE_SHORT: &str = "Manual capture: verified source is short of its closed frame count";
pub(crate) const MANUAL_TRACK_MISMATCH: &str = "Recording did not contain the approved audio layout";
pub(crate) const REPLAY_PRESENTATION_MISMATCH: &str = "Replay MP4 video duration differs from decoded interval";

#[cfg(any(target_os = "linux", test))]
mod recovery;
#[cfg(target_os = "linux")]
pub(crate) use recovery::RecordingRecoveryPreview;
#[cfg(target_os = "linux")]
#[derive(Clone)]
pub(crate) struct RecordingRecoveryRead {
    pub(crate) progress: Arc<Mutex<Option<io::Result<RecordingRecoveryPreview>>>>,
    cursor: Arc<Mutex<Option<recovery::ColdScan>>>,
    root: PathBuf,
    owner: u64,
    visit: Arc<AtomicBool>,
    seen: Arc<Mutex<Instant>>,
    guard_checked: Arc<Mutex<Instant>>,
    guard_busy: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
impl RecordingRecoveryRead {
    // Only an actually retained page may refresh its visit. A minimized or
    // otherwise unpublished viewport that stops receiving frames expires.
    pub(crate) fn refresh_visit(&self) -> bool {
        let Ok(mut seen)=self.seen.lock() else { return false; };
        if !self.visit.load(Ordering::Acquire) || seen.elapsed()>=Duration::from_secs(2) {
            self.visit.store(false,Ordering::Release);
            return false;
        }
        *seen=Instant::now();
        drop(seen);
        self.check_retained_identity();
        true
    }

    pub(crate) fn root_matches(&self, root:Option<&Path>) -> bool {
        root==Some(self.root.as_path())
    }

    fn check_retained_identity(&self) {
        // No filesystem operation on the presentation thread. An idle
        // result has a cheap worker recheck while visibly retained, and
        // does not enumerate/inspect further journal entries.
        if !self.progress.try_lock().is_ok_and(|p|p.as_ref().is_some_and(Result::is_ok)) {
            return;
        }
        let Ok(mut checked)=self.guard_checked.try_lock() else { return; };
        if checked.elapsed()<Duration::from_millis(500)
            || self.guard_busy.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).is_err()
        { return; }
        *checked=Instant::now();
        drop(checked);
        let read=self.clone();
        if std::thread::Builder::new().name("aurora-rec-cold-identity".into()).spawn(move||{
            if read.visit.load(Ordering::Acquire) && let Ok(mut cursor)=read.cursor.try_lock() {
                if cursor.as_ref().is_some_and(|scan|!scan.still_here(&||read.visit.load(Ordering::Acquire))) {
                    *cursor=None;
                    read.visit.store(false,Ordering::Release);
                    if let Ok(mut output)=read.progress.lock(){*output=Some(Err(io::ErrorKind::Interrupted.into()));}
                }
            } // an active step performs its own identity checks
            read.guard_busy.store(false,Ordering::Release);
        }).is_err() {
            self.guard_busy.store(false,Ordering::Release);
        }
    }
}

#[cfg(target_os = "linux")]
use crate::bigpicture::system::recording_audio::{RecordingAudioReceipt, RecordingAudioScope};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CAPTURE_LEASE_MS: u64 = 750;
/// Only the trusted runtime observer may construct/publish this exact current
/// account, game launch generation, and compositor-verified exclusive output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecordingScope {
    pub account: u64,
    pub app_id: u32,
    pub session: u64,
    pub output: String,
}
impl RecordingScope {
    pub(crate) fn valid(&self) -> bool {
        self.account != 0 && self.app_id != 0 && self.session != 0 && !self.output.is_empty()
            && self.output.len() <= 128 && self.output.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b,b'-'|b'_'|b'.'))
    }
}
#[cfg(target_os = "linux")]
impl RecordingAudioScope for RecordingScope {
    fn recording_audio_key(&self) -> (u64, u32, u64, &str) { (self.account,self.app_id,self.session,&self.output) }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordingSaveAdmission {
    pub job_id: u64,
    pub expected_path: PathBuf,
    pub scope: RecordingScope,
}
// Presentation-only witnesses. These cannot authorize capture, stop, save,
// recovery, or publication, and never retain a clip/path.
struct ManualNoticeTarget {
    scope: RecordingScope,
    login_epoch: u64,
}

impl ManualNoticeTarget {
    fn matches(&self, scope: Option<&RecordingScope>, login_epoch: u64) -> bool {
        login_epoch != 0 && self.login_epoch == login_epoch && scope == Some(&self.scope)
    }
}

struct PendingManualStart {
    target: ManualNoticeTarget,
    started_unix_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManualStartReadback {
    Wait,
    Ready,
    Retire,
}

impl PendingManualStart {
    fn readback(
        &self, phase: Option<RecordingCapabilityReadback>, active: bool,
    ) -> ManualStartReadback {
        use ManualStartReadback::*;
        let Some(readback) = phase else { return Wait; };
        if readback.sealed_replay_ms.is_some() { return Retire; }
        match readback.phase {
            RecordingReadbackPhase::Starting => Wait,
            RecordingReadbackPhase::Healthy { started_unix_secs }
                if active && started_unix_secs == self.started_unix_secs => Ready,
            _ => Retire,
        }
    }
}

struct PendingManualClose {
    target: ManualNoticeTarget,
    job_id: u64,
    closed: std::sync::mpsc::Receiver<u64>,
}

impl PendingManualClose {
    fn take(
        slot: &mut Option<Self>, scope: Option<&RecordingScope>, login_epoch: u64,
    ) -> Option<u64> {
        let pending = slot.as_ref()?;
        if !pending.target.matches(scope, login_epoch) {
            *slot = None;
            return None;
        }
        match pending.closed.try_recv() {
            Ok(job_id) => {
                let expected = slot.take()?.job_id;
                (job_id != 0 && job_id == expected).then_some(job_id)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                *slot = None;
                None
            }
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn record_explicit_manual_close(
    observer: Option<std::sync::mpsc::SyncSender<u64>>, receipt: ManualCaptureReceipt,
    permit: &PublicationPermit, scope: Option<&RecordingScope>, job_id: u64,
) {
    // This is the native worker's successfully closed stream, not a reserved
    // save ticket, an Idle readback, or a successful final publication.
    if let Some(observer) = observer
        && scope.is_some_and(RecordingScope::valid)
        && job_id != 0 && receipt.frames.is_some_and(|frames| frames != 0) && permit.valid()
    {
        let _ = observer.try_send(job_id);
    }
}

#[cfg(test)]
mod w52_manual_transition_receipts {
    use super::*;

    fn scope() -> RecordingScope {
        RecordingScope { account: 11, app_id: 7, session: 13, output: "synthetic-output".into() }
    }

    fn target() -> ManualNoticeTarget {
        ManualNoticeTarget { scope: scope(), login_epoch: 5 }
    }

    fn close_channel(job_id: u64) -> (std::sync::mpsc::SyncSender<u64>, Option<PendingManualClose>) {
        let (send, closed) = std::sync::mpsc::sync_channel(1);
        (send, Some(PendingManualClose { target: target(), job_id, closed }))
    }

    #[test]
    fn first_frame_needs_the_exact_manual_attempt_not_a_replay_or_starting() {
        use RecordingReadbackPhase::*;
        use ManualStartReadback as Verdict;
        let started = PendingManualStart { target: target(), started_unix_secs: 9 };
        let manual = |phase| Some(RecordingCapabilityReadback { phase, sealed_replay_ms: None });
        let healthy = Healthy { started_unix_secs: 9 };
        assert!(started.target.matches(Some(&scope()), 5));
        assert!(!started.target.matches(Some(&scope()), 6));
        assert!(!started.target.matches(None, 5));
        let mut other = scope();
        other.session += 1;
        assert!(!started.target.matches(Some(&other), 5));
        assert_eq!(started.readback(None, false), Verdict::Wait);
        assert_eq!(started.readback(manual(Starting), false), Verdict::Wait);
        assert_eq!(started.readback(manual(healthy), true), Verdict::Ready);
        for phase in [Idle, Stopping, Failed { reason: "synthetic fault" }, Healthy { started_unix_secs: 8 }] {
            assert_eq!(started.readback(manual(phase), true), Verdict::Retire);
        }
        assert_eq!(started.readback(manual(healthy), false), Verdict::Retire);
        for ms in [0, 30_000] {
            assert_eq!(started.readback(Some(RecordingCapabilityReadback {
                phase: healthy, sealed_replay_ms: Some(ms),
            }), true), Verdict::Retire);
        }
    }

    #[test]
    fn handoff_spends_the_exact_close_only_once_before_a_save_terminal() {
        let scope = scope();
        let (send, mut slot) = close_channel(17);
        // Admission doesn't prove completion.
        assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), None);
        assert!(slot.is_some());
        let permit = PublicationPermit::new();
        record_explicit_manual_close(Some(send.clone()), ManualCaptureReceipt { audio: false, frames: Some(3) },
            &permit, Some(&scope), 17);
        // No save receipt, path, indexing, or successful publication in this test.
        assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), Some(17));
        assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), None);
        assert!(send.try_send(17).is_err());
    }

    #[test]
    fn failed_mismatched_or_retired_close_cannot_reenter_current_ui() {
        let scope = scope();
        for stale_job in [0, 16, 18] {
            let (send, mut slot) = close_channel(17);
            send.try_send(stale_job).unwrap();
            assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), None);
            assert!(slot.is_none());
            assert!(send.try_send(17).is_err());
        }
        let mut other = scope.clone();
        other.output = "other-output".into();
        for (target, epoch) in [(None, 5), (Some(&scope), 0), (Some(&scope), 6), (Some(&other), 5)] {
            let (send, mut slot) = close_channel(17);
            send.try_send(17).unwrap();
            assert_eq!(PendingManualClose::take(&mut slot, target, epoch), None);
            assert!(slot.is_none());
            assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), None);
        }
        let (send, mut slot) = close_channel(17);
        drop(send); // worker exits without a successful close (including early fault)
        assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), None);
        assert!(slot.is_none());
    }

    #[test]
    fn cover_or_ordinary_exit_does_not_complete_an_explicit_manual_stop() {
        let scope = scope();
        let permit = PublicationPermit::new();
        let receipt = || ManualCaptureReceipt { audio: false, frames: Some(2) };
        let (send, mut slot) = close_channel(17);
        // Even with a positive native close, cover/ordinary exit has no observer.
        record_explicit_manual_close(None, receipt(), &permit, Some(&scope), 17);
        assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), None);
        assert!(slot.is_some());
        record_explicit_manual_close(Some(send.clone()), receipt(), &permit, Some(&scope), 17);
        // A closed old generation cannot retroactively toast in the new one.
        assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 6), None);
        assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), None);
        assert!(send.try_send(17).is_err());
    }

    #[test]
    fn only_explicit_authorized_native_positive_close_mints_stop_evidence() {
        let scope = scope();
        for (frames, current, expected, job) in [
            (None, true, Some(&scope), 17),
            (Some(0), true, Some(&scope), 17),
            (Some(1), false, Some(&scope), 17),
            (Some(1), true, None, 17),
            (Some(1), true, Some(&scope), 0),
        ] {
            let (send, mut slot) = close_channel(17);
            let permit = PublicationPermit::new();
            if !current { permit.revoke(); }
            record_explicit_manual_close(Some(send), ManualCaptureReceipt { audio: false, frames },
                &permit, expected, job);
            assert_eq!(PendingManualClose::take(&mut slot, Some(&scope), 5), None);
            assert!(slot.is_none());
        }
        // A native close made by the cover/legacy path has no explicit observer.
        record_explicit_manual_close(None, ManualCaptureReceipt { audio: false, frames: Some(2) },
            &PublicationPermit::new(), Some(&scope), 17);
    }
}

// The descriptor's own Drop can request another producer frame. Retire the
// original stream *before* dropping an uncredited descriptor; allow release
// only after the caller has rechecked both authorization and source identity.
#[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
struct HeldSurfaceFrame<F, R: FnOnce()> {
    frame: F,
    retire: Option<R>,
}
#[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
impl<F, R: FnOnce()> HeldSurfaceFrame<F, R> {
    fn new(frame: F, retire: R) -> Self { Self { frame, retire: Some(retire) } }
    fn recycle(self, grant: &CaptureGrant, source_current: impl FnOnce() -> bool) {
        // Returning the fd may enqueue a new buffer request. Keep that actual
        // Drop inside the same lease lock as revocation, not after a bool check.
        let _ = grant.submit_if_current(|| {
            let mut held = self;
            if source_current() { held.retire = None; }
            drop(held);
            Ok(())
        });
        // If admission failed, dropping the uninvoked closure retires first.
    }
}
#[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
impl<F, R: FnOnce()> std::ops::Deref for HeldSurfaceFrame<F, R> {
    type Target = F;
    fn deref(&self) -> &F { &self.frame }
}
#[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
impl<F, R: FnOnce()> Drop for HeldSurfaceFrame<F, R> {
    fn drop(&mut self) {
        if let Some(retire) = self.retire.take() { retire(); }
    }
}

/// Transient contention is not a readback grant. Only the manual key
/// controller may retain the current segment after Busy; it must reobserve
/// Healthy and consume a new physical edge before attempting Stop again.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum ManualKeyReadiness { Ready, Busy, Invalid }

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum ManualKeyStopError { Busy, Failed(&'static str) }
impl ManualKeyStopError {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Busy => "Recording was not stopped. Press again or use Quick Access to confirm.",
            Self::Failed(reason) => reason,
        }
    }
}

#[derive(Clone)]
struct ReviewedRetention {
    scope: RecordingScope,
    minutes: Option<u16>,
    ceiling: u16,
}
impl ReviewedRetention {
    fn new(scope: RecordingScope, minutes: Option<u16>, global: u16) -> Self {
        Self { scope, minutes, ceiling: minutes.unwrap_or(global).clamp(MIN_BUFFER_MINUTES,MAX_BUFFER_MINUTES) }
    }
    fn tighten(&mut self, global: u16) {
        self.ceiling = self.ceiling.min(self.minutes.unwrap_or(global).clamp(MIN_BUFFER_MINUTES,MAX_BUFFER_MINUTES));
    }
    fn set_title(&mut self, owner:u64, game:u32, minutes:Option<u16>, global:u16) {
        if (self.scope.account,self.scope.app_id)==(owner,game) { self.minutes=minutes;self.tighten(global); }
    }
}

#[derive(Clone)]
struct CaptureGrant {
    scope: RecordingScope,
    /// None is irreversible revocation; a late heartbeat cannot resurrect it.
    seen: Arc<Mutex<Option<Instant>>>,
    // The supplier callback is nonblocking even while a nonblocking submit
    // holds the lease mutex; otherwise the callback would self-revoke.
    clock:Arc<(Instant,AtomicU64)>,
    // An explicit first-party ordinary manual cover or same-scope manual
    // Stop may finish an already admitted private in-memory packet.
    // This never permits acquisition of another packet.
    ordinary_cover:Arc<std::sync::atomic::AtomicBool>,
    manual_pcm:Arc<super::recording_audio::ManualPcmFence>,
    max_bytes:Arc<AtomicU64>,
    storage_ceiling:Arc<AtomicU64>,
    ring_limits:Arc<Mutex<(usize,u64)>>,
    // Only meaningful for an individually authorized background grant.
    // None means inherit the global preference, not unlimited retention.
    retention_override: Option<u16>,
    mode: Option<RecordingMode>,
    #[cfg(target_os = "linux")]
    replay_source: Arc<Mutex<Option<std::sync::Weak<ReplayLedger>>>>,
    #[cfg(target_os = "linux")]
    audio: Option<RecordingAudioReceipt>,
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    audio_intent:Option<Arc<Mutex<Option<crate::odin_sway::game_capture::RecordingAudioIntent>>>>,
}
impl CaptureGrant {
    fn new(scope: RecordingScope, seen: Instant) -> Self { Self { scope, seen: Arc::new(Mutex::new(Some(seen))),clock:Arc::new((seen,AtomicU64::new(CAPTURE_LEASE_MS))),ordinary_cover:Arc::new(std::sync::atomic::AtomicBool::new(false)),manual_pcm:Arc::new(super::recording_audio::ManualPcmFence::default()),max_bytes:Arc::new(AtomicU64::new(u64::MAX)),storage_ceiling:Arc::new(AtomicU64::new(u64::MAX)),ring_limits:Arc::new(Mutex::new((usize::MAX,u64::MAX))),retention_override:None,mode:None,
        #[cfg(target_os = "linux")]
        replay_source: Arc::new(Mutex::new(None)),
        #[cfg(target_os = "linux")]
        audio: None,
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        audio_intent:None,
    } }
    fn valid(&self) -> bool { self.seen.lock().is_ok_and(|s| s.is_some_and(|t| t.elapsed().as_millis() <= CAPTURE_LEASE_MS as u128)) }
    // A busy lock may only preserve an unspent same-segment UI attempt
    // while its original atomic lease is still fresh. This is never Ready
    // and cannot open, renew, stop or save a capture.
    fn manual_seen_status(&self) -> ManualKeyReadiness {
        match self.seen.try_lock() {
            Ok(seen) if seen.is_some_and(|t| t.elapsed().as_millis() <= u128::from(CAPTURE_LEASE_MS)) =>
                ManualKeyReadiness::Ready,
            Err(std::sync::TryLockError::WouldBlock) => {
                let deadline=self.clock.1.load(Ordering::Acquire);
                if deadline!=0 && self.clock.0.elapsed().as_millis()<=u128::from(deadline)
                    && !self.ordinary_cover.load(Ordering::Acquire) {
                    ManualKeyReadiness::Busy
                } else { ManualKeyReadiness::Invalid }
            }
            _ => ManualKeyReadiness::Invalid,
        }
    }
    #[cfg(any(target_os = "linux", test))]
    fn submit_if_current<T>(&self, submit: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let last = self.seen.lock().map_err(|_|io::Error::other("recording lease unavailable"))?;
        if self.budget()==0 || !last.is_some_and(|t| t.elapsed().as_millis() <= CAPTURE_LEASE_MS as u128) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // Keep the lock across only the nonblocking admission, never a frame
        // read, codec probe, pipe wait or child shutdown.
        submit()
    }
    #[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
    fn claim_game_source<T>(&self, open: impl FnOnce(&RecordingScope) -> io::Result<T>) -> io::Result<T> {
        // The observer emits None before a replacement can reuse this scope.
        // Serialize the single native claim with that revocation: a worker
        // delayed since confirmation must never request even the first buffer
        // from a new same-sized window under the old grant.
        self.submit_if_current(|| open(&self.scope))
    }
    fn renew(&self, now: Instant) -> bool {
        let Ok(mut last) = self.seen.lock() else { return false; };
        if last.is_some_and(|t| now.saturating_duration_since(t).as_millis() <= CAPTURE_LEASE_MS as u128) {
            *last = Some(now);
            let expires=(now.saturating_duration_since(self.clock.0).as_millis().min(u64::MAX as u128) as u64).saturating_add(CAPTURE_LEASE_MS);
            self.clock.1.store(expires,Ordering::Release);true
        } else {
            *last = None;
            self.manual_pcm.retire();
            self.clock.1.store(0, Ordering::Release);
            drop(last);
            #[cfg(target_os = "linux")]
            self.stop_replay_source();
            false
        }
    }
    #[cfg(target_os = "linux")]
    fn bind_replay_source(&self, ledger: &Arc<ReplayLedger>) -> Result<(), &'static str> {
        let seen = self.seen.lock().map_err(|_| "Recording authorization unavailable")?;
        if !seen.is_some_and(|at| at.elapsed().as_millis() <= u128::from(CAPTURE_LEASE_MS)) {
            return Err("Current recording authorization expired");
        }
        let mut slot = self.replay_source.lock().map_err(|_| "Replay source unavailable")?;
        if slot.is_some() {
            return Err("Replay source already assigned");
        }
        *slot = Some(Arc::downgrade(ledger));
        Ok(())
    }
    #[cfg(target_os = "linux")]
    fn stop_replay_source(&self) {
        let ledger = self.replay_source.lock().ok()
            .and_then(|slot| slot.as_ref().and_then(std::sync::Weak::upgrade));
        if let Some(ledger) = ledger {
            ledger.stop_source();
        }
    }
    fn revoke(&self) {
        if let Ok(mut s)=self.seen.lock(){*s=None;self.manual_pcm.retire();}
        else{self.manual_pcm.retire();}
        self.clock.1.store(0,Ordering::Release);
        #[cfg(target_os = "linux")]
        self.stop_replay_source();
        #[cfg(target_os="linux")]
        if let Some(audio)=self.audio.as_ref(){audio.revoke();}
    }
    #[cfg(target_os="linux")]
    fn fence_ordinary_cover(&self)->bool{
        let Ok(mut seen)=self.seen.lock() else{return false;};
        if !seen.is_some_and(|t|t.elapsed().as_millis()<=u128::from(CAPTURE_LEASE_MS)){return false;}
        // Synchronized with submit_if_current: no packet can gain admission
        // after this point. A writer with an accepted prefix owns private bytes.
        self.ordinary_cover.store(true,Ordering::Release);
        self.manual_pcm.retire(); // ordinary cover never grants a new PCM tail
        *seen=None;self.clock.1.store(0,Ordering::Release);true
    }
    #[cfg(target_os="linux")]
    fn fence_manual_stop(&self, scope: &RecordingScope) -> bool {
        if &self.scope!=scope || self.budget()==0
            || !self.replay_source.lock().is_ok_and(|slot|slot.is_none()){return false;}
        let Ok(mut seen)=self.seen.lock()else{return false;};
        let now=Instant::now();
        let Some(deadline)=seen.and_then(|at|at.checked_add(Duration::from_millis(CAPTURE_LEASE_MS)))
            .filter(|&until|now<until) else{return false;};
        // Freeze the raw reader before revoking the live clock. A separate
        // one-shot tail-only state never renews the original grant.
        if !self.manual_pcm.begin_tail(now,deadline){return false;}
        self.ordinary_cover.store(true,Ordering::Release);
        *seen=None;self.clock.1.store(0,Ordering::Release);true
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    fn explicit_pcm_tail_current(&self)->bool{
        self.audio_intent.is_some() && self.manual_pcm.tail_current()
    }
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    fn explicit_pcm_tail_current(&self)->bool{false}
    /// Freeze the live source and its verified closes in the same critical
    /// section. Unlike manual cover, even a partially submitted frame gets no
    /// ordinary-cover exception. The retained bytes are only closed fragments.
    #[cfg(target_os="linux")]
    fn fence_background_cover<'a>(&self, scope: &RecordingScope, ledger: &'a Arc<ReplayLedger>,
        clock: impl FnOnce() -> Instant) -> Option<(Instant, std::sync::MutexGuard<'a, ReplayLedgerState>)>
    {
        let mut seen = self.seen.lock().ok()?;
        if &self.scope != scope || self.budget() == 0
            || !self.replay_source.lock().ok()?.as_ref()?.ptr_eq(&Arc::downgrade(ledger))
        {
            return None;
        }
        let mut state = ledger.state.lock().ok()?;
        let now = clock();
        if !seen.is_some_and(|t| now.saturating_duration_since(t).as_millis() <= u128::from(CAPTURE_LEASE_MS))
            || state.source_stopped || state.ended || state.error.is_some()
            || state.last_frame.is_none_or(|t| now.saturating_duration_since(t).as_millis() > u128::from(MAX_CAPTURE_GAP_MS))
        {
            return None;
        }
        *seen = None;
        self.manual_pcm.retire();
        self.clock.1.store(0, Ordering::Release);
        ledger.commit_source_stop(&mut state);
        Some((now, state))
    }
    fn set_budget(&self,bytes:u64){
        self.max_bytes.fetch_min(bytes,Ordering::AcqRel);
        let mut limit=self.ring_limits.lock().unwrap_or_else(|e|e.into_inner());
        limit.1=limit.1.min(self.budget());
    }
    fn limit_segments(&self,count:usize){
        let mut limit=self.ring_limits.lock().unwrap_or_else(|e|e.into_inner());
        limit.0=limit.0.min(count);
    }
    fn restrict_title_retention(&mut self, owner:u64, app_id:u32, master:RecordingMode, global_minutes:u16, minutes:Option<u16>) {
        if self.scope.account != owner || self.scope.app_id != app_id || self.effective_mode(master) != RecordingMode::Background {
            return;
        }
        self.retention_override=minutes;
        self.limit_segments(self.retention_limit(global_minutes));
    }
    fn retention_limit(&self, global_minutes: u16) -> usize {
        live_segment_limit_minutes(self.retention_override.unwrap_or(global_minutes))
    }
    fn budget(&self)->u64{self.max_bytes.load(Ordering::Acquire)}
    fn limit_storage_ceiling(&self, bytes:u64) { self.storage_ceiling.fetch_min(bytes, Ordering::AcqRel); }
    fn storage_ceiling(&self)->u64{self.storage_ceiling.load(Ordering::Acquire)}
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    fn with_audio_intent(&mut self)->Result<(),&'static str>{
        let clock=self.clock.clone();
        let gate=self.manual_pcm.clone();
        let still_allowed=Arc::new(move||{
            let deadline=clock.1.load(Ordering::Acquire);
            (deadline!=0&&clock.0.elapsed().as_millis()<=u128::from(deadline))
                || gate.tail_current()
        });
        let intent=crate::odin_sway::recording_scope::begin_game_audio_intent(&self.scope,true,still_allowed,self.manual_pcm.clone())
            .map_err(|_|"Game audio confirmation unavailable")?;
        self.audio_intent=Some(Arc::new(Mutex::new(Some(intent))));Ok(())
    }
    fn effective_mode(&self,global:RecordingMode)->RecordingMode{
        if global==RecordingMode::Off{RecordingMode::Off}else{self.mode.unwrap_or(global)}
    }
}

/// Minimum allowed ring-buffer duration in minutes.
pub(crate) const MIN_BUFFER_MINUTES: u16 = 5;
/// Maximum allowed ring-buffer duration in minutes.
pub(crate) const MAX_BUFFER_MINUTES: u16 = 120;
/// Default ring-buffer duration in minutes.
pub(crate) const DEFAULT_BUFFER_MINUTES: u16 = 30;

/// Minimum allowed local recording storage quota in GiB.
pub(crate) const MIN_STORAGE_GB: u16 = 1;
/// Maximum allowed local recording storage quota in GiB.
pub(crate) const MAX_STORAGE_GB: u16 = 64;
/// Default local recording storage quota in GiB.
pub(crate) const DEFAULT_STORAGE_GB: u16 = 8;

/// Default quick-save recent clip duration in seconds.
pub(crate) const DEFAULT_CLIP_DURATION_SECS: u32 = 30;

const BYTES_PER_GIB: u64 = 1024 * 1024 * 1024;
const RING_SEGMENT_SECS: u32 = 15;
const RECORDING_CONFIG_FILENAME: &str = "recording.json";
const RECORDINGS_DIR_NAME: &str = "recordings";
const RING_SUBDIR_NAME: &str = ".ring";

/// Recording capture mode persisted in `$XDG_CONFIG_HOME/aurora/recording.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RecordingMode {
    #[default]
    Off,
    Manual,
    Background,
}

/// Video encoding quality preset for local recordings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RecordingQuality {
    Low,
    #[default]
    Medium,
    High,
}

impl RecordingQuality {
    /// Target CRF value for H.264 software/VAAPI fallback encoding.
    pub(crate) const fn crf(self) -> &'static str {
        match self {
            Self::Low => "28",
            Self::Medium => "23",
            Self::High => "18",
        }
    }

    /// Approximate bitrate in kbps used for encoder hints and duration estimates.
    pub(crate) const fn bitrate_kbps(self) -> u32 {
        match self {
            Self::Low => 4_000,
            Self::Medium => 8_000,
            Self::High => 16_000,
        }
    }
}

/// Handheld maximum video height choices. Zero keeps the authorized game source.
pub(crate) const RECORDING_MAX_HEIGHTS: [u16; 7] = [0, 1440, 1200, 1080, 800, 720, 480];

/// Snapshot when capture starts. A live ring must never mix encoder settings.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecordingVideo {
    quality: RecordingQuality,
    max_height: u16,
    allow_hardware_encoding: bool,
}

/// Actual encoder of the same live, acknowledged native capture, not a preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordingEncoderReadback { Hardware, Software }

#[cfg(any(all(target_os = "linux", target_arch = "aarch64"), test))]
impl RecordingVideo {
    // Source layout is validated before this call. A native frame retains the
    // existing one-pixel pad for odd 4:2:0 dimensions, never a resampled image.
    fn resize(self, width: u32, height: u32) -> Option<(u32, u32)> {
        let cap = u32::from(self.max_height);
        if cap == 0 || height <= cap {
            return None;
        }
        // Nearest even width, bounded by the original. Keep the entire game
        // surface, including portrait and ultrawide edges.
        let pairs = (u64::from(width) * u64::from(cap) + u64::from(height))
            / (2 * u64::from(height));
        Some(((pairs as u32 * 2).min(width & !1), cap))
    }
}

/// Persisted Game Recording configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RecordingConfig {
    pub mode: RecordingMode,
    /// Rolling background buffer length in minutes, clamped to `5..=120`.
    pub buffer_minutes: u16,
    pub quality: RecordingQuality,
    /// Zero is automatic. Applies on the next capture, independently of bitrate.
    pub max_height: u16,
    /// Maximum local clip storage in GiB, clamped to `1..=64`.
    pub max_storage_gb: u16,
    /// Try the advertised native hardware encoder first. Otherwise use software only.
    pub allow_hardware_encoding: bool,
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            mode: RecordingMode::Off,
            buffer_minutes: DEFAULT_BUFFER_MINUTES,
            quality: RecordingQuality::Medium,
            max_height: 0,
            max_storage_gb: DEFAULT_STORAGE_GB,
            allow_hardware_encoding: true,
        }
    }
}

impl RecordingConfig {
    /// Return a copy of this configuration with all numeric bounds clamped.
    pub(crate) fn clamped(self) -> Self {
        Self {
            mode: self.mode,
            buffer_minutes: clamp_u16(self.buffer_minutes, MIN_BUFFER_MINUTES, MAX_BUFFER_MINUTES),
            quality: self.quality,
            max_height: if RECORDING_MAX_HEIGHTS.contains(&self.max_height) { self.max_height } else { 0 },
            max_storage_gb: clamp_u16(self.max_storage_gb, MIN_STORAGE_GB, MAX_STORAGE_GB),
            allow_hardware_encoding: self.allow_hardware_encoding,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn video(&self) -> RecordingVideo {
        RecordingVideo { quality: self.quality, max_height: self.max_height,
            allow_hardware_encoding: self.allow_hardware_encoding }
    }

    /// Maximum allowed recording storage quota in bytes.
    pub(crate) const fn max_storage_bytes(&self) -> u64 {
        let gb = clamp_u16(self.max_storage_gb, MIN_STORAGE_GB, MAX_STORAGE_GB) as u64;
        gb.saturating_mul(BYTES_PER_GIB)
    }

    /// Maximum number of rolling ring-buffer segments for `buffer_minutes`.
    pub(crate) const fn max_ring_segments(&self) -> usize {
        let mins = clamp_u16(self.buffer_minutes, MIN_BUFFER_MINUTES, MAX_BUFFER_MINUTES) as u32;
        let total_secs = mins.saturating_mul(60);
        let segs = total_secs.div_ceil(RING_SEGMENT_SECS);
        if segs == 0 { 1 } else { segs as usize }
    }
}

const fn clamp_u16(val: u16, min: u16, max: u16) -> u16 {
    if val < min {
        min
    } else if val > max {
        max
    } else {
        val
    }
}

/// Result of updating the recording preference. Preference persistence and
/// post-commit teardown of an active capture session are distinct phases:
/// once the preference is durably saved and applied, teardown failure never
/// rolls back the preference to recording, never auto-starts capture, and
/// never claims an unfinished worker has already exited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecordingTeardownOutcome {
    Clean,
    Stopping {
        #[allow(dead_code)]
        scope: Option<RecordingScope>,
        #[allow(dead_code)]
        job_id: Option<u64>,
    },
    Failed {
        #[allow(dead_code)]
        scope: Option<RecordingScope>,
        #[allow(dead_code)]
        job_id: Option<u64>,
        reason: &'static str,
        #[allow(dead_code)]
        recovery_path: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordingConfigCommit {
    pub mode: RecordingMode,
    pub teardown: RecordingTeardownOutcome,
}

#[derive(Debug)]
pub(crate) enum RecordingConfigUpdateError {
    Preflight {
        kind: io::ErrorKind,
        reason: &'static str,
    },
    Persist(io::Error),
}

impl RecordingConfigUpdateError {
    fn into_io(self) -> io::Error {
        match self {
            Self::Preflight { kind, reason } => io::Error::new(kind, i18n::tr(reason).to_string()),
            Self::Persist(err) => err,
        }
    }
}

enum ManualStopOutcome {
    Idle,
    Launched {
        job_id: u64,
        scope: Option<RecordingScope>,
        expected: Option<PathBuf>,
    },
    SpawnFailed {
        job_id: u64,
        scope: Option<RecordingScope>,
        reason: &'static str,
        recovery_path: Option<PathBuf>,
    },
}

#[cfg(target_os = "linux")]
const RING_START_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(target_os = "linux")]
const RING_START_TIMEOUT_REASON: &str = "Replay start timed out";

/// Live recording lifecycle state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecordingState {
    Idle,
    Recording {
        started_unix_secs: u64,
        app_id: Option<u32>,
    },
    Saving,
    Unavailable {
        reason: &'static str,
    },
}


/// Fixed product copy for the recording/replay status surface. Only these
/// known reasons can become translation keys. Backend diagnostics and path
/// text stay in the original receipt/state; they never reach the main view.
const CAPTURE_STATUS_KEYS: &[&str] = &[
    "Approved game recording backend is unavailable",
    "Game audio authorization unavailable",
    "Game audio recording failed",
    "Rebuilding game audio. Saving needs a new complete 30-second window.",
    "Game audio output changed. Restore it and review recording again, or choose video only.",
    "Game audio is muted. Unmute it and review recording again, or choose video only.",
    "No first approved recording frame",
    "Recording source unavailable",
    "Recording storage limit reached",
    "Replay capture ended unsuccessfully",
    "Replay has no live frame timeline yet",
    "Replay source crossed suspend or wake generation",
    "Replay stopped: storage quota or segment integrity error",
    "Unable to start replay capture worker",
    "Unable to start replay stop worker",
    // Existing explicit capability, permission, storage and save classes.
    "Checking recording support",
    "Recording backend unavailable on this device",
    "A portal-selected screen is required",
    "Recording unavailable: GStreamer pipewiresrc plugin not installed",
    "Recording unavailable: compositor lacks Wayland screencopy & pipewiresrc",
    "Recording process exited unexpectedly",
    "Recording authorization cancelled or expired",
    "Recording scope changed or expired",
    "No authorized game recording session",
    "Recording requires confirmation of the currently running game and exclusive output",
    "Recording is busy",
    "Enable recording in Settings first",
    "Enable background recording in Settings first",
    "Stop background recording first",
    "Stop the manual recording first",
    "Recording encoder unavailable",
    "Replay buffer requires ffmpeg for bounded segments",
    "No replay segments have been recorded yet",
    "Local recording directory is unavailable",
    "Recording directory changed",
    "Unsafe recordings directory",
    "Recording destination volume is full",
    "Recording destination filesystem quota exceeded",
    "Recording destination is read-only",
    "Recording destination is missing or unmounted",
    "Recording destination permission denied",
    "Recording destination I/O error",
    "Recording storage limit reached; review saved recordings in Media.",
    "Recording writeback failed",
    "Recording export failed",
    "Clip export requires ffmpeg",
    "FFmpeg could not export the clip",
    "Clip source changed before export",
    "Clip source changed during export",
    "Could not publish clip without overwriting media",
    "Recording save not confirmed",
    "Replay capture stopped unexpectedly",
    "Recording state changed",
];

#[derive(Clone, Copy)]
enum CaptureStatusKind { Unavailable, SaveFailure, ReplayFailure }

fn capture_reason_key(reason: &str, kind: CaptureStatusKind) -> &'static str {
    if let Some(&key) = CAPTURE_STATUS_KEYS.iter().find(|&&key| key == reason) {
        return key;
    }
    // These are exact, stable legacy internal reasons, not user data.
    match reason {
        "Recording authorization expired" => return "Recording authorization cancelled or expired",
        "Waiting for the approved game stream" => return "No first approved recording frame",
        "Replay is rebuilding continuous game audio" => return "Rebuilding game audio. Saving needs a new complete 30-second window.",
        "game playback changed audio output" | MANUAL_PCM_OUTPUT_CHANGED => return "Game audio output changed. Restore it and review recording again, or choose video only.",
        "game playback is muted" | MANUAL_PCM_MUTED => return "Game audio is muted. Unmute it and review recording again, or choose video only.",
        MANUAL_PCM_FAILED => return "Game audio recording failed",
        "Recording requires the approved Sway game stream" => return "Approved game recording backend is unavailable",
        "Replay start cancelled" => return "Recording state changed",
        "Replay start timed out" => return "Replay capture ended unsuccessfully",
        "Recording produced no video data" => return "Recording save not confirmed",
        "Failed to spawn recording save worker" => return "Recording save not confirmed",
        _ => {}
    }
    // Some original state constructors already localized a fixed capability
    // reason at creation time. Recognize ONLY immutable catalog matches, even
    // across a language switch; never reuse the incoming text as a key.
    // If two known keys translate identically, do not guess their meaning.
    let mut matched = None;
    for &key in CAPTURE_STATUS_KEYS {
        if i18n::Lang::ALL.into_iter().any(|lang| i18n::tr_for_language(lang, key) == reason) {
            if matched.is_some_and(|previous| previous != key) {
                matched = None;
                break;
            }
            matched = Some(key);
        }
    }
    matched.unwrap_or(match kind {
        CaptureStatusKind::Unavailable => "Recording source unavailable",
        CaptureStatusKind::SaveFailure => "Recording save not confirmed",
        CaptureStatusKind::ReplayFailure => "Replay capture ended unsuccessfully",
    })
}

fn capture_reason_for_language(reason: &str, kind: CaptureStatusKind, lang: i18n::Lang) -> &'static str {
    i18n::tr_for_language(lang, capture_reason_key(reason, kind))
}

pub(crate) fn capture_unavailable_label(reason: &str) -> &'static str {
    capture_reason_for_language(reason, CaptureStatusKind::Unavailable, i18n::language())
}

pub(crate) fn capture_save_failure_label(reason: &str) -> &'static str {
    capture_reason_for_language(reason, CaptureStatusKind::SaveFailure, i18n::language())
}

fn recording_state_label(state: &RecordingState, lang: i18n::Lang) -> &'static str {
    match state {
        RecordingState::Recording { .. } => i18n::tr_for_language(lang, "Recording"),
        RecordingState::Saving => i18n::tr_for_language(lang, "Saving"),
        RecordingState::Idle => i18n::tr_for_language(lang, "Idle"),
        RecordingState::Unavailable { reason } => capture_reason_for_language(reason, CaptureStatusKind::Unavailable, lang),
    }
}

/// Current backend evidence, not a new entitlement to record or publish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordingReadbackPhase {
    Idle,
    Starting,
    /// Existing audio owner has positively proved a bounded same-source
    /// recovery, but its new continuous closed replay is not ready to save.
    RebuildingGameAudio,
    Healthy { started_unix_secs: u64 },
    Stopping,
    Failed { reason: &'static str },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecordingCapabilityReadback {
    pub phase: RecordingReadbackPhase,
    /// Background only. Zero means no closed interval for this exact scope.
    /// None means not Background; busy/stale callers receive no readback.
    pub sealed_replay_ms: Option<u64>,
}

/// Inclusive-start / exclusive-end trim window in seconds for local clip export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClipTrimRange {
    pub start_secs: u32,
    pub end_secs: u32,
}

impl ClipTrimRange {
    /// Returns `true` when the trim range has a strictly positive duration.
    pub(crate) const fn is_valid(self) -> bool {
        self.end_secs > self.start_secs
    }

    /// Validate signed input before conversion and bind the exclusive end to
    /// the measured source length, in the gallery's whole-second units.
    pub(crate) fn checked(start: i64, end: i64, total_secs: u32) -> Option<Self> {
        let range = Self { start_secs: u32::try_from(start).ok()?, end_secs: u32::try_from(end).ok()? };
        (range.is_valid() && range.end_secs <= total_secs).then_some(range)
    }

    /// Trimmed clip duration in seconds (`0` if invalid).
    pub(crate) const fn duration_secs(self) -> u32 {
        self.end_secs.saturating_sub(self.start_secs)
    }
}

/// Inclusive start and exclusive end on the same container-relative clock as
/// decoded video PTS. Values are integer milliseconds, never rounded display seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClipTrimRangeMs {
    pub start_ms: u64,
    pub end_ms: u64,
}

impl ClipTrimRangeMs {
    const MAX_MS: u64 = u32::MAX as u64 * 1000;

    pub(crate) fn checked(start_ms: i64, end_ms: i64, total_ms: u64) -> Option<Self> {
        let range = Self { start_ms: start_ms.try_into().ok()?, end_ms: end_ms.try_into().ok()? };
        (range.valid() && range.end_ms <= total_ms).then_some(range)
    }

    fn valid(self) -> bool {
        self.start_ms < self.end_ms && self.end_ms <= Self::MAX_MS
    }

    pub(crate) fn duration_ms(self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

impl From<ClipTrimRange> for ClipTrimRangeMs {
    fn from(range: ClipTrimRange) -> Self {
        Self { start_ms: u64::from(range.start_secs) * 1000, end_ms: u64::from(range.end_secs) * 1000 }
    }
}

// Decimal seconds for FFmpeg and filenames; no binary float and no unit suffix.
// Whole-second cuts retain their historic filename.
/// Format a measured save receipt without rounding into the next whole second.
pub(crate) fn saved_clip_seconds(ms: u64) -> String {
    trim_seconds_text(ms)
}

fn trim_seconds_text(ms: u64) -> String {
    if ms % 1000 == 0 { (ms / 1000).to_string() }
    else { format!("{}.{:03}", ms / 1000, ms % 1000) }
}

/// Detected capture backend binary on Linux.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RecorderBackend {
    #[cfg(any(target_os = "linux", test))]
    WfRecorder(PathBuf),
    #[cfg(any(target_os = "linux", test))]
    WlScreenrec(PathBuf),
    #[cfg(any(target_os = "linux", test))]
    NativeGameCaptureFfmpeg { ffmpeg: PathBuf, encoder: VideoEncoder },
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum VideoEncoder { X264, V4l2, OpenH264, Mpeg4 }

#[cfg(any(target_os = "linux", test))]
impl VideoEncoder {
    fn name(self) -> &'static str {
        match self { Self::X264 => "libx264", Self::V4l2 => "h264_v4l2m2m",
            Self::OpenH264 => "libopenh264", Self::Mpeg4 => "mpeg4" }
    }
    fn capture_candidates(list: &str, allow_hardware: bool) -> impl Iterator<Item = Self> + '_ {
        Self::candidates(list).filter(move |&candidate| allow_hardware || candidate != Self::V4l2)
    }
    fn candidates(list: &str) -> impl Iterator<Item = Self> + '_ {
        [Self::V4l2, Self::X264, Self::OpenH264, Self::Mpeg4].into_iter().filter(move |e| {
            list.lines().any(|l| {
                let mut fields = l.split_whitespace();
                fields.next().is_some_and(|f| f.len() == 6 && f.starts_with('V'))
                    && fields.next() == Some(e.name())
            })
        })
    }
}

const RECORDING_VOLUME_FULL: &str = "Recording destination volume is full";
const RECORDING_FILESYSTEM_QUOTA: &str = "Recording destination filesystem quota exceeded";
const RECORDING_VOLUME_READ_ONLY: &str = "Recording destination is read-only";
const RECORDING_VOLUME_MISSING: &str = "Recording destination is missing or unmounted";
const RECORDING_VOLUME_PERMISSION_DENIED: &str = "Recording destination permission denied";
const RECORDING_VOLUME_IO_ERROR: &str = "Recording destination I/O error";

fn recording_volume_exhausted(reason: &str) -> bool {
    matches!(reason, RECORDING_VOLUME_FULL | RECORDING_FILESYSTEM_QUOTA)
}

fn recording_storage_fault(reason: &str) -> bool {
    matches!(
        reason,
        RECORDING_VOLUME_FULL
            | RECORDING_FILESYSTEM_QUOTA
            | RECORDING_VOLUME_READ_ONLY
            | RECORDING_VOLUME_MISSING
            | RECORDING_VOLUME_PERMISSION_DENIED
            | RECORDING_VOLUME_IO_ERROR
    )
}

fn recording_volume_error(error: &io::Error) -> Option<&'static str> {
    match error.kind() {
        io::ErrorKind::StorageFull => return Some(RECORDING_VOLUME_FULL),
        io::ErrorKind::QuotaExceeded => return Some(RECORDING_FILESYSTEM_QUOTA),
        io::ErrorKind::ReadOnlyFilesystem => return Some(RECORDING_VOLUME_READ_ONLY),
        io::ErrorKind::NotFound => return Some(RECORDING_VOLUME_MISSING),
        io::ErrorKind::PermissionDenied => return Some(RECORDING_VOLUME_PERMISSION_DENIED),
        _ => {}
    }
    #[cfg(target_os = "linux")]
    {
        match error.raw_os_error() {
            Some(libc::ENOSPC) => Some(RECORDING_VOLUME_FULL),
            Some(libc::EDQUOT) => Some(RECORDING_FILESYSTEM_QUOTA),
            Some(libc::EROFS) => Some(RECORDING_VOLUME_READ_ONLY),
            Some(libc::ENOENT | libc::ENODEV | libc::ENXIO | libc::ESTALE) => Some(RECORDING_VOLUME_MISSING),
            Some(libc::EACCES | libc::EPERM) => Some(RECORDING_VOLUME_PERMISSION_DENIED),
            Some(libc::EIO) => Some(RECORDING_VOLUME_IO_ERROR),
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn recording_io_reason(error: io::Error, fallback: &'static str) -> &'static str {
    recording_volume_error(&error).unwrap_or(fallback)
}

/// Specific reason why local screen recording is unavailable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BackendUnavailableReason {
    #[default]
    Generic,
    #[cfg(any(target_os = "linux", test))]
    GameCaptureOnly,
    ProbeUnavailable(&'static str),
    #[cfg(any(target_os = "linux", test))]
    MissingPipeWirePlugin,
    #[cfg(any(target_os = "linux", test))]
    UnsupportedCompositor,
    #[cfg(any(target_os = "linux", test))]
    PortalSelectionRequired,
}

/// Cached off-thread probe result for encoder binaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BackendCaps {
    recorder: Option<RecorderBackend>,
    ffmpeg: Option<PathBuf>,
    unavailable_reason: BackendUnavailableReason,
}

impl BackendCaps {
    fn advertises_native_recording_hardware(&self) -> bool {
        #[cfg(any(target_os = "linux", test))]
        { matches!(self.recorder.as_ref(), Some(RecorderBackend::NativeGameCaptureFfmpeg {
            encoder: VideoEncoder::V4l2, ..
        })) }
        #[cfg(not(any(target_os = "linux", test)))]
        { false }
    }

    fn game_capture_readiness(
        &self,
        unavailable: fn(&Self) -> &'static str,
    ) -> Result<(), &'static str> {
        match self.recorder.as_ref() {
            #[cfg(any(target_os = "linux", test))]
            Some(RecorderBackend::NativeGameCaptureFfmpeg { .. }) => Ok(()),
            Some(_) => Err("Approved game recording backend is unavailable"),
            None => Err(unavailable(self)),
        }
    }

    /// Passive UI translates these same keys after releasing the manager.
    fn unavailable_reason_key(&self) -> &'static str {
        match self.unavailable_reason {
            BackendUnavailableReason::Generic => "Recording backend unavailable on this device",
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::GameCaptureOnly => "Recording requires the approved Sway game stream",
            BackendUnavailableReason::ProbeUnavailable(reason) => reason,
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::PortalSelectionRequired => "A portal-selected screen is required",
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::MissingPipeWirePlugin => {
                "Recording unavailable: GStreamer pipewiresrc plugin not installed"
            }
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::UnsupportedCompositor => {
                "Recording unavailable: compositor lacks Wayland screencopy & pipewiresrc"
            }
        }
    }

    fn unavailable_reason_text(&self) -> &'static str {
        match self.unavailable_reason {
            BackendUnavailableReason::Generic => unavailable_reason(),
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::GameCaptureOnly => "Recording requires the approved Sway game stream",
            BackendUnavailableReason::ProbeUnavailable(reason) => reason,
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::PortalSelectionRequired => i18n::t!("A portal-selected screen is required"),
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::MissingPipeWirePlugin => {
                i18n::t!("Recording unavailable: GStreamer pipewiresrc plugin not installed")
            }
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::UnsupportedCompositor => {
                i18n::t!("Recording unavailable: compositor lacks Wayland screencopy & pipewiresrc")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MediaToolProblem {
    Missing,
    PermissionDenied,
    TimedOut,
    Failed,
}

impl MediaToolProblem {
    fn from_io(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::Missing,
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            _ => Self::Failed,
        }
    }

    fn reason(self, validator: bool) -> &'static str {
        match (validator, self) {
            (false, Self::Missing) => "FFmpeg is not installed",
            (false, Self::PermissionDenied) => "FFmpeg cannot be executed",
            (false, Self::TimedOut) => "FFmpeg support check timed out",
            (false, Self::Failed) => "FFmpeg support check failed",
            (true, Self::Missing) => "FFprobe is not installed",
            (true, Self::PermissionDenied) => "FFprobe cannot be executed",
            (true, Self::TimedOut) => "FFprobe support check timed out",
            (true, Self::Failed) => "FFprobe support check failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordingTools {
    ffmpeg: Result<PathBuf, MediaToolProblem>,
    ffprobe: Result<PathBuf, MediaToolProblem>,
}

impl Default for RecordingTools {
    fn default() -> Self {
        Self { ffmpeg: Err(MediaToolProblem::Missing), ffprobe: Err(MediaToolProblem::Missing) }
    }
}

impl RecordingTools {
    fn inspect(
        mut resolve: impl FnMut(&str) -> Result<PathBuf, MediaToolProblem>,
        mut verify: impl FnMut(&Path) -> Result<(), MediaToolProblem>,
    ) -> Self {
        let mut inspect = |bin: &str| -> Result<PathBuf, MediaToolProblem> {
            let path = resolve(bin)?;
            verify(&path)?;
            Ok(path)
        };
        Self { ffmpeg: inspect("ffmpeg"), ffprobe: inspect("ffprobe") }
    }

    fn paths(&self) -> Result<(&Path, &Path), &'static str> {
        let ffmpeg = self.ffmpeg.as_deref().map_err(|e| e.reason(false))?;
        let ffprobe = self.ffprobe.as_deref().map_err(|e| e.reason(true))?;
        Ok((ffmpeg, ffprobe))
    }
}

#[cfg(target_os = "linux")]
fn probe_media_tool(path: &Path) -> Result<(), MediaToolProblem> {
    use std::process::Stdio;
    // A version query has no media inputs and cannot block on a stdout/stderr
    // pipe. This is only reachability; content/target proof remains separate.
    let mut child = media_command(path)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| MediaToolProblem::from_io(&error))?;
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() { Ok(()) } else { Err(MediaToolProblem::Failed) };
            }
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                terminate_and_reap(&mut child);
                return Err(MediaToolProblem::from_io(&error));
            }
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            terminate_and_reap(&mut child);
            return Err(MediaToolProblem::TimedOut);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

#[derive(Clone, Debug, Default)]
struct BackendDiscovery {
    caps: BackendCaps,
    tools: RecordingTools,
}

#[derive(Default)]
struct ProbeCell {
    pending: bool,
    checked: Option<(Instant, Result<BackendDiscovery, &'static str>)>,
    // Closing an already running capture may not be refused just because the
    // display capability cache is being refreshed.
    last_ffmpeg: Option<PathBuf>,
}

impl ProbeCell {
    fn ttl(result: &Result<BackendDiscovery, &'static str>) -> Duration {
        if result.as_ref().is_ok_and(|found| found.tools.paths().is_ok()) {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(5)
        }
    }

    fn fresh(&self, now: Instant) -> Option<&Result<BackendDiscovery, &'static str>> {
        let (checked_at, result) = self.checked.as_ref()?;
        (now.saturating_duration_since(*checked_at) < Self::ttl(result)).then_some(result)
    }

    fn begin(&mut self, now: Instant) -> bool {
        if self.pending || self.checked.as_ref().is_some_and(|(at, result)| {
            // Refresh good results before expiry to avoid flashing "checking"
            // at every routine refresh; failed results have a retry cooldown.
            let ttl = Self::ttl(result);
            let refresh_after = if ttl > Duration::from_secs(5) {
                ttl - Duration::from_secs(7)
            } else {
                ttl
            };
            now.saturating_duration_since(*at) < refresh_after
        }) {
            return false;
        }
        self.pending = true;
        true
    }

    fn finish(&mut self, now: Instant, result: Result<BackendDiscovery, &'static str>) {
        if let Ok(found) = &result {
            self.last_ffmpeg = found.caps.ffmpeg.clone();
        }
        self.checked = Some((now, result));
        self.pending = false;
    }
}

static BACKEND_PROBE: OnceLock<Arc<Mutex<ProbeCell>>> = OnceLock::new();
static GLOBAL_MANAGER: OnceLock<Mutex<RecordingManager>> = OnceLock::new();
static CLIP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
#[cfg(any(target_os = "linux", test))]
static RING_PREFIX_SEQ: AtomicU64 = AtomicU64::new(1);
static RECORDING_SAVE_JOB_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(any(target_os = "linux", test))]
fn next_ring_segment_prefix(session: u64) -> String {
    let seq = RING_PREFIX_SEQ.fetch_add(1, Ordering::Relaxed);
    // Keep a single all-digit session token so is_ring_segment_extension stays
    // strict while guaranteeing uniqueness across same-second restarts and NTP steps.
    format!("ring_{session}{seq:020}_")
}
fn next_recording_save_job() -> u64 {
    let ns=SystemTime::now().duration_since(UNIX_EPOCH)
        .ok().and_then(|t|u64::try_from(t.as_nanos()).ok()).unwrap_or(1);
    let mut issued=0;
    let _=RECORDING_SAVE_JOB_SEQ.fetch_update(Ordering::Relaxed,Ordering::Relaxed,
        |last|{issued=last.saturating_add(1).max(ns);Some(issued)});
    issued
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RecordingAssetContainer { Mp4, Matroska }

/// Persistent, owner-scoped receipt for the actual verified file, not the
/// expected output name originally presented when admitting the save.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordingAssetReceipt {
    pub scope: RecordingScope,
    pub job_id: u64,
    pub path: PathBuf,
    pub duration_ms: u64,
    pub container: RecordingAssetContainer,
    pub sha256: String,
    stamp: TrimSourceStamp,
}

#[cfg(any(target_os = "linux", test))]
impl RecordingAssetReceipt {
    /// Returns the file identity captured by this verified receipt.
    pub(in crate::bigpicture) fn publication_stamp(&self) -> TrimSourceStamp {
        self.stamp
    }
}

/// Completion order, not submission order. Scope is captured at admission,
/// never inferred from an app being browsed or the current login at completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordingSaveReceipt {
    pub job_id: u64,
    pub requested_app_id: Option<u32>,
    pub expected_path: Option<PathBuf>,
    pub result: Result<PathBuf, &'static str>,
    pub scope: Option<RecordingScope>,
    pub duration_ms: Option<u64>,
    /// Private source or exact visible-but-unconfirmed final file retained
    /// after failure; never a success path or an authority to re-export.
    pub recovery_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub(crate) struct PublicationPermit(Arc<Mutex<bool>>,Option<Instant>,Arc<OnceLock<Instant>>,Arc<std::sync::atomic::AtomicBool>,Option<Arc<SaveJobControl>>,Option<Arc<super::recording_audio::ManualPcmFence>>);
impl PublicationPermit {
    pub(crate) fn new()->Self{Self::through(None)}
    fn through(until:Option<Instant>)->Self{
        Self(Arc::new(Mutex::new(true)),until,Arc::new(OnceLock::new()),Arc::new(std::sync::atomic::AtomicBool::new(false)),None,None)
    }
    fn for_manual_pcm_tail(mut self,gate:Option<Arc<super::recording_audio::ManualPcmFence>>)->Self{
        self.5=gate;self
    }
    fn for_managed_save(mut self) -> Self {
        debug_assert!(self.4.is_none());
        self.4 = Some(Arc::new(SaveJobControl::new()));
        self
    }
    #[cfg(target_os = "linux")]
    fn advance_save_job(&self, phase: SaveJobPhase) {
        if let Some(job) = &self.4 { job.advances_to(phase); }
    }
    fn user_cancel_requested(&self) -> bool {
        self.4.as_ref().is_some_and(|job| job.phase() == SaveJobPhase::Cancelling)
    }
    fn preserve_manual_private_source(&self, reason: &str) -> bool {
        // A no-clobber link may fail for lack of blocks/quota after the one-shot
        // claim. Keep the original private source, not the uncreated target.
        // This exception requires that very job's claim and no later revocation.
        self.valid() || (self.not_expired()
            && (self.user_cancel_requested() || reason == "Recording storage limit reached"
                || (recording_volume_exhausted(reason) && self.4.as_ref()
                    .is_some_and(|job| job.phase() == SaveJobPhase::Publishing))))
    }
    fn try_cancel_save_job(&self) -> bool {
        // This is the existing short one-shot permit mutex, never a worker I/O lock.
        let Ok(mut open) = self.0.try_lock() else { return false; };
        let accepted=*open && self.not_expired()
            && self.4.as_ref().is_some_and(|job| job.has_worker() && job.request_cancel());
        if accepted {
            *open = false;
            if let Some(gate)=&self.5{gate.retire();}
        }
        accepted
    }
    pub(crate) fn revoke(&self){
        self.3.store(true,Ordering::Release);
        if let Some(gate)=&self.5{gate.retire();}
        if let Ok(mut valid)=self.0.lock(){*valid=false;}
    }
    pub(crate) fn valid(&self)->bool{
        self.0.lock().is_ok_and(|v|*v) && self.not_expired()
            && self.4.as_ref().is_none_or(|job| job.phase().can_cancel())
    }
    fn not_expired(&self)->bool{self.not_expired_at(Instant::now())}
    fn not_expired_at(&self, now: Instant) -> bool {
        !self.3.load(Ordering::Acquire) && self.1.is_none_or(|until| now < until) && self.2.get().is_none_or(|until| now < *until)
    }
    #[cfg(any(target_os="linux",test))]
    fn carry_through_cover(&self, now: Instant, deadline: Instant) -> bool {
        let Ok(mut valid) = self.0.lock() else { return false; };
        // The worker holds this same gate over its one-shot commit. Neither
        // a second cover nor a consumed/revoked permit can issue another right.
        if *valid && now < deadline && self.not_expired_at(now)
            && self.4.as_ref().is_none_or(|job| job.phase().can_cancel())
            && self.2.set(deadline).is_ok() {
            return true;
        }
        *valid = false;
        false
    }
    // Trim also has a cancellation flag checked inside the publish gate.
    // A UI revocation does not wait for a worker's already-claimed commit.
    #[cfg(target_os="linux")]
    pub(crate) fn revoke_trim_if_idle(&self){
        self.3.store(true,Ordering::Release);
        if let Ok(mut valid)=self.0.try_lock(){*valid=false;}
    }
    pub(crate) fn publish<T>(&self, action:impl FnOnce()->Result<T,&'static str>)->Result<T,&'static str>{
        let mut valid=self.0.lock().map_err(|_|"Recording publication authorization unavailable")?;
        if !*valid||!self.not_expired(){return Err("Recording publication authorization revoked");}
        if self.4.as_ref().is_some_and(|job| !job.claim_publication()) {
            return Err("Recording publication authorization revoked");
        }
        *valid=false; // one-shot terminal claim, even if publication fails
        // The claim is the linearization point. No UI/cover revocation waits
        // on the worker's filesystem, digest, fsync or manifest readback.
        drop(valid);
        action()
    }
}
#[derive(Clone, Debug, Default)]
struct AsyncSaveStatus {
    ring_pruned: usize,
    in_flight: usize,
    last_completed_clip: Option<PathBuf>,
    last_error: Option<&'static str>,
    // None for capture/start errors without a FIFO terminal. Draining an
    // unrelated older job must not acknowledge a newer independent fault.
    last_error_job: Option<u64>,
    pending_delivery: std::collections::VecDeque<RecordingSaveReceipt>,
    // One FIFO remains the only destructive consumer. The indexed receipt is
    // a non-consumptive projection for Media/QAM, deduplicated by job id.
    completed: std::collections::BTreeMap<u64, RecordingSaveReceipt>,
    scoped_pending: std::collections::BTreeMap<u64, RecordingScope>,
    save_permits: std::collections::BTreeMap<u64, PublicationPermit>,
    // Only completed cancellation deliveries wait for their own actual worker exit.
    cancel_exits: std::collections::BTreeMap<u64, Arc<SaveJobControl>>,
    #[cfg(any(target_os="linux",test))]
    replay_reads: std::collections::BTreeMap<u64, Arc<ReplayReadTicket>>,
}

#[derive(Clone, Copy)]
enum SaveNoticeAck { DrainedReceipts, OffTransition }

impl AsyncSaveStatus {
    fn has_active_save(&self) -> bool {
        self.in_flight > 0 || !self.cancel_exits.is_empty()
    }

    // Retire only the transient notification. Keep the indexed terminal receipt
    // and its reason available to the exact owner and job after FIFO delivery.
    fn delivery_settled(&self) -> bool {
        !self.has_active_save() && self.pending_delivery.is_empty()
            && self.scoped_pending.is_empty() && self.save_permits.is_empty()
    }

    fn clear_settled_error(&mut self, ack: SaveNoticeAck) -> bool {
        if !self.delivery_settled() { return false; }
        if matches!(ack, SaveNoticeAck::OffTransition) || self.last_error_job.is_some() {
            self.clear_error();
        }
        true
    }

    fn clear_error(&mut self) {
        self.last_error = None;
        self.last_error_job = None;
    }

    fn note_error(&mut self, reason: &'static str, job: Option<u64>) {
        // A capture/start fault has no terminal receipt. Other jobs still own
        // their indexed and FIFO results, not this independent notification.
        // Only another independent fault or an explicit reset can replace it.
        if job.is_some() && self.last_error.is_some() && self.last_error_job.is_none() {
            return;
        }
        self.last_error = Some(reason);
        self.last_error_job = job;
    }

    fn scope_has_pending_save(&self, scope: &RecordingScope) -> bool {
        self.scoped_pending.values().any(|pending| pending == scope)
            || self.cancel_exits.keys().any(|job| {
                self.completed.get(job).is_some_and(|receipt| receipt.scope.as_ref() == Some(scope))
            })
    }

    fn delivery_ready(&self, job: u64) -> bool {
        self.cancel_exits.get(&job).is_none_or(|worker| worker.worker_exited())
    }

    fn take_ready_receipt(&mut self) -> Option<(RecordingSaveReceipt, bool, bool)> {
        let idx = self.pending_delivery.iter().position(|r| self.delivery_ready(r.job_id))?;
        let receipt = self.pending_delivery.remove(idx)?;
        let retired_cancel = self.cancel_exits.remove(&receipt.job_id).is_some();
        let settled = self.clear_settled_error(SaveNoticeAck::DrainedReceipts);
        Some((receipt, retired_cancel, settled))
    }

    // Actual joined worker exit, not a cancelled request or phase hint.
    // Collect identities while locked, then consume via the normal one-shot
    // terminal path after dropping this lock. No file is read or removed.
    fn unreported_worker_exits(&self) -> Vec<(u64,RecordingScope)> {
        self.scoped_pending.iter().filter_map(|(&id,scope)| {
            let control=self.save_permits.get(&id)?.4.as_ref()?;
            (control.worker_exited() && !self.completed.contains_key(&id))
                .then(||(id,scope.clone()))
        }).collect()
    }

    fn job_permit(&self, scope: &RecordingScope, job: u64) -> Option<&PublicationPermit> {
        (job != 0 && self.scoped_pending.get(&job) == Some(scope))
            .then(|| self.save_permits.get(&job)).flatten()
    }
}

#[cfg(any(target_os="linux",test))]
impl AsyncSaveStatus {
    fn replay_interval_pending(&self, scope: &RecordingScope, ticket: &ReplayReadTicket) -> bool {
        self.replay_reads.iter().any(|(job, other)| {
            self.scoped_pending.get(job) == Some(scope)
                && other.source.ptr_eq(&ticket.source)
                && (other.begin, other.end) == (ticket.begin, ticket.end)
        })
    }

    fn check_replay_admission(&self, scope: &RecordingScope, ticket: &ReplayReadTicket,
        permit: &PublicationPermit) -> Result<(), &'static str>
    {
        if !permit.valid() { return Err("Recording publication authorization revoked"); }
        if self.replay_interval_pending(scope, ticket) { return Err(REPLAY_SEGMENT_REQUESTED); }
        // A cancelled receipt may be queued before its original worker exits.
        // Keep counting that worker, but not a delivered/undelivered receipt
        // whose worker has already finished.
        let cancelling = self.cancel_exits.values()
            .filter(|worker| !worker.worker_exited()).count();
        if self.in_flight.saturating_add(cancelling) >= 2 {
            return Err("Replay save is busy");
        }
        Ok(())
    }

    fn revoke_replays_for_scope(&self, scope: &RecordingScope) {
        // An explicit stop may arrive after ordinary cover already fenced the
        // capture source. Retire only that scope's admitted replay readers,
        // never an unrelated manual finalizer or another session.
        for job in self.replay_reads.keys() {
            if self.scoped_pending.get(job) == Some(scope)
                && let Some(permit) = self.save_permits.get(job)
            {
                permit.revoke();
            }
        }
    }

    fn carry_precover_replays(&self, scope: &RecordingScope, ledger: &Arc<ReplayLedger>,
        frozen: &ReplayLedgerState, cutoff: Instant) -> Option<Instant>
    {
        let source = Arc::downgrade(ledger);
        let trustworthy = frozen.source_stopped && !frozen.ended && frozen.error.is_none();
        self.save_permits.iter().filter_map(|(job, permit)| {
            let eligible = self.replay_reads.get(job).and_then(|read| {
                let deadline = *read.deadline.get()?;
                (trustworthy && self.scoped_pending.get(job) == Some(scope) && read.source.ptr_eq(&source)
                    && cutoff < deadline
                    && read.end.checked_sub(read.begin) == Some(u64::from(DEFAULT_CLIP_DURATION_SECS) * 1000)
                    && read.proved_segments(frozen, cutoff).is_ok_and(|p| p.is_some_and(|segments|
                        segments.windows(2).all(|pair| pair[0].end_ms >= pair[1].start_ms))))
                    .then_some(deadline)
            });
            if let Some(deadline) = eligible {
                if permit.carry_through_cover(cutoff, deadline) {
                    return Some(deadline);
                }
            }
            permit.revoke();
            None
        }).max()
    }
}

#[cfg(target_os = "linux")]
enum Capture {
    External(std::process::Child),
    #[cfg(test)]
    FrozenFixture, // synthetic closed file, no capture/device/process
    #[cfg(target_arch = "aarch64")]
    Native(screencopy::Capture),
}

// Move the count and the audio expectation together through direct Stop
// and the delayed, one-shot cover save. Only legacy/fixture captures lack
// the native pipe's frame count.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy)]
struct ManualCaptureReceipt {
    audio: bool,
    frames: Option<u64>,
}

#[cfg(any(target_os = "linux", test))]
impl ManualCaptureReceipt {
    fn accepts_decode(self, decoded: u64) -> bool {
        decoded > 0 && self.frames.is_none_or(|count| count == decoded)
    }

    fn checked_source_decode(self, decoded: Option<(u64, u64)>) -> Result<(u64,u64), &'static str> {
        match decoded {
            Some((ms, frames)) if self.accepts_decode(frames) => Ok((ms, frames)),
            Some((_, frames)) if frames > 0 && self.frames.is_some_and(|closed| frames < closed) =>
                Err(MANUAL_SOURCE_SHORT),
            _ => Err("Recording source could not be decoded completely"),
        }
    }

    fn checked_source_audio(self, observed: Option<GameAudioObservation>) -> Result<bool, &'static str> {
        let observed = observed.ok_or("Recording audio layout could not be verified")?;
        if observed.tracks != usize::from(self.audio) { return Err(MANUAL_TRACK_MISMATCH); }
        observed.layout.filter(|&audio| audio == self.audio)
            .ok_or("Recording audio layout could not be verified")
    }

    fn accepts_remux(self, (raw_ms, raw_count): (u64, u64), (ms, count): (u64, u64)) -> bool {
        // Stream copy cannot legitimately discard most of a short capture or
        // multiply its length just because all frame records still exist.
        // Keep the normal long-clip tolerance and 2 ms for rounded probes;
        // a mismatching remux falls back to the independently verified MKV.
        let shorter = ms.min(raw_ms);
        raw_ms > 0 && self.accepts_decode(raw_count) && count == raw_count
            && tail_output_duration_ok(ms, raw_ms)
            && ms.abs_diff(raw_ms) <= (shorter / 2).max(2)
    }
}

#[cfg(target_os = "linux")]
impl Capture {
    fn running(&mut self) -> bool {
        match self {
            Self::External(child) => matches!(wait_through_interrupt(|| child.try_wait()), Ok(None)),
            #[cfg(target_arch = "aarch64")]
            Self::Native(worker) => worker.running(),
            #[cfg(test)] Self::FrozenFixture=>true,
        }
    }
    fn ready(&self) -> bool {
        match self {
            Self::External(_) => true,
            #[cfg(target_arch = "aarch64")]
            Self::Native(capture) => capture.ready(),
            #[cfg(test)]
            Self::FrozenFixture => true,
        }
    }
    fn audio_expected(&self) -> bool {
        match self {
            Self::External(_) => false,
            #[cfg(target_arch = "aarch64")]
            Self::Native(capture) => capture.audio_expected(),
            #[cfg(test)]
            Self::FrozenFixture => false,
        }
    }
    fn manual_terminal_fault(&self) -> Option<&'static str> {
        match self {
            #[cfg(target_arch = "aarch64")]
            Self::Native(worker) => worker.manual_terminal_fault(),
            _ => None,
        }
    }
    fn close_manual(&mut self) -> Result<ManualCaptureReceipt, &'static str> {
        let audio = self.audio_expected();
        #[cfg(target_arch = "aarch64")]
        if let Self::Native(worker) = self {
            return Ok(ManualCaptureReceipt { audio, frames: Some(worker.finish_frames()?) });
        }
        if !self.finish() { return Err("Recording encoder could not finalize the stream"); }
        Ok(ManualCaptureReceipt { audio, frames: None })
    }
    fn finish(&mut self) -> bool {
        match self {
            Self::External(child) => stop_child_gracefully(child),
            #[cfg(target_arch = "aarch64")]
            Self::Native(worker) => worker.finish(),
            #[cfg(test)] Self::FrozenFixture=>true,
        }
    }
}

// Native encoder emits a CSV row only after each segment has been closed.
// Use monotonically increasing names; the ring's own pruner, never the
// encoder's segment_wrap, retires old immutable fragments.
const LIVE_SEGMENT_SECS:u32=2;
fn live_segment_limit_minutes(minutes:u16)->usize {
    let minutes = minutes.clamp(MIN_BUFFER_MINUTES, MAX_BUFFER_MINUTES);
    (u32::from(minutes)*60).div_ceil(LIVE_SEGMENT_SECS) as usize + 1
}
#[cfg(any(target_os="linux",test))]
const TIMELINE_TOL_MS:u64=150;
#[cfg(any(target_os="linux",test))]
const MAX_CAPTURE_GAP_MS:u64=150;
#[cfg(any(target_os="linux",test))]
const SEGMENT_GAP_TOL_MS:u64=50;
// Keep a complete, recent source coverage window, not a synthetic clock.
// At the highest supported cadence, this comfortably includes the replay
// cutoff plus multiple delayed close callbacks, even during an encoder burst.
#[cfg(any(target_os = "linux", test))]
const SOURCE_HISTORY_MS: u64 = (DEFAULT_CLIP_DURATION_SECS as u64 + 6) * 1000;
#[cfg(any(target_os = "linux", test))]
const MAX_SOURCE_SAMPLES: usize = 8192;
#[cfg(any(target_os = "linux", test))]
const CLOSE_SOURCE_WAIT: Duration = Duration::from_millis(TIMELINE_TOL_MS);
#[cfg(any(target_os = "linux", test))]
const REPLAY_SOURCE_STOPPED: &str = "Replay source stopped before segment verification";
#[cfg(any(target_os = "linux", test))]
const REPLAY_SEGMENT_REQUESTED: &str = "This replay segment is already being saved or was saved";
#[cfg(any(target_os="linux",test))]
#[derive(Clone,Debug)]
struct ClosedReplaySegment {
    seq:u64, start_ms:u64, end_ms:u64, path:PathBuf, stamp:TrimSourceStamp, closed_at:Instant,
}
// One completed PCM block awaiting video + one being transferred, exactly
// the existing mux edge allowance. Interior gaps have no such allowance.
#[cfg(any(target_os="linux",test))]
const GAME_PCM_EDGE_NS:u64=40_000_000;
#[cfg(any(target_os="linux",test))]
const REPLAY_AUDIO_REBUILDING:&str="Replay is rebuilding continuous game audio";

#[cfg(any(target_os="linux",test))]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct ReplayAudioWindow {
    generation:u64,
    origin_ns:u64,
    start_ns:u64,
    end_ns:u64,
}

#[cfg(any(target_os="linux",test))]
impl ReplayAudioWindow {
    fn covers(self,origin:u64,begin_ms:u64,end_ms:u64,requested_ms:u64,live_edge:bool)->bool {
        if origin==0||self.origin_ns!=origin||self.start_ns<origin||self.end_ns<=self.start_ns
            || end_ms<=begin_ms || (self.generation!=0&&end_ms-begin_ms<requested_ms){return false;}
        let Some(begin)=begin_ms.checked_mul(1_000_000).and_then(|ms|origin.checked_add(ms))else{return false};
        let Some(end)=end_ms.checked_mul(1_000_000).and_then(|ms|origin.checked_add(ms))else{return false};
        let start_ok=if self.generation==0&&begin_ms==0 {
            self.start_ns-origin<=GAME_PCM_EDGE_NS
        }else{self.start_ns<=begin};
        // The bounded start/edge allowances cannot create audio where the
        // actual accepted PCM does not overlap this short video interval.
        // Keep the same substantial real-content floor as final AAC proof;
        // a live edge may await its remaining PCM, not manufacture a token.
        let span=end-begin;
        let overlap=self.end_ns.min(end).saturating_sub(self.start_ns.max(begin));
        start_ok && overlap>0 && overlap>=span.div_ceil(2)
            && end<=self.end_ns.saturating_add(if live_edge {GAME_PCM_EDGE_NS}else{0})
    }
}

#[cfg(any(target_os="linux",test))]
#[derive(Default)]
struct ReplayLedgerState{
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    capture_wake: Option<super::recording_audio::WakeFence>,
    // Optional only for an explicitly game-audio-authorized capture. No
    // provider is installed for a video-only recording.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    capture_audio:Option<screencopy::ReplayAudioReadback>,
    #[cfg(test)]
    fixture_audio:Option<Result<ReplayAudioWindow,&'static str>>,
    #[cfg(test)]
    fixture_audio_rejoining:bool,
    origin:Option<(Instant,SystemTime)>,
    last_frame:Option<Instant>,
    latest_ms:u64,
    pts_origin:Option<u64>,
    source_pts:Option<(u64,u64)>,
    accepted_source_ms: std::collections::VecDeque<u64>,
    // Arrival witnesses carry only a proven source-relative PTS, never pixels.
    // Retain the same bounded source run used by exact replay coverage.
    source_arrivals: std::collections::VecDeque<(Instant, u64)>,
    source_stopped: bool,
    next_seq:u64,
    last_end:Option<u64>,
    closed:std::collections::VecDeque<ClosedReplaySegment>,
    readers:usize,
    // Removed from the readable prefix until old-source I/O settles.
    pruning: Option<(u64, TrimSourceStamp)>,
    // Per-source close sequence; retained only while that fragment is in the ring.
    saved_replay_segments: std::collections::BTreeSet<u64>,
    ended:bool,
    error:Option<&'static str>,
}
// A positive encoder inventory hint belongs to one ring source only. It
// carries no media data, and never substitutes for export/decode verification.
#[cfg(any(target_os="linux",test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplayEncoderKey {
    executable: PathBuf,
    stamp: TrimSourceStamp,
    version: String,
}
#[cfg(any(target_os="linux",test))]
#[derive(Default)]
struct ReplaySoftwareInventory {
    positive: Mutex<Option<(ReplayEncoderKey, VideoEncoder)>>,
}
#[cfg(any(target_os="linux",test))]
impl ReplaySoftwareInventory {
    fn select(&self, key: Option<&ReplayEncoderKey>, current: &impl Fn()->bool,
        probe: impl FnOnce()->Option<VideoEncoder>) -> Option<VideoEncoder>
    {
        if !current() { return None; }
        // Never wait on a process while holding this lock or the ring ledger.
        if let Some(key) = key {
            if let Some(codec) = self.positive.lock().ok().and_then(|slot|
                slot.as_ref().filter(|(saved, _)| saved == key).map(|(_, codec)| *codec)) {
                return (current() && codec != VideoEncoder::V4l2).then_some(codec);
            }
        }
        let codec = probe().filter(|codec| *codec != VideoEncoder::V4l2)?;
        if !current() { return None; }
        if let Some(key) = key {
            if let Ok(mut slot) = self.positive.lock() {
                *slot = Some((key.clone(), codec));
            }
        }
        Some(codec)
    }

    fn invalidate(&self, key: Option<&ReplayEncoderKey>) {
        if let Some(key) = key {
            if let Ok(mut slot) = self.positive.lock() {
                if slot.as_ref().is_some_and(|(saved, _)| saved == key) { *slot = None; }
            }
        }
    }
}

#[cfg(target_os="linux")]
fn replay_encoder_stamp(path: &Path) -> Option<(PathBuf, TrimSourceStamp)> {
    let executable = fs::canonicalize(path).ok()?;
    let stamp = TrimSourceStamp::read(&executable).ok()?;
    Some((executable, stamp))
}
#[cfg(target_os="linux")]
impl ReplayEncoderKey {
    fn still_current(&self, path: &Path) -> bool {
        replay_encoder_stamp(path).is_some_and(|(executable, stamp)|
            executable == self.executable && stamp == self.stamp)
    }
}
#[cfg(target_os="linux")]
fn replay_encoder_key(path: &Path, current: &impl Fn()->bool)
    -> Result<Option<ReplayEncoderKey>, &'static str>
{
    let before = replay_encoder_stamp(path);
    // This replaces the prior per-save FFmpeg reachability probe: retain the
    // fresh exact version/build/library report and bind it to the executable.
    let version = bounded_media_output_while(media_command(path).arg("-version"),
        Duration::from_secs(2), current).ok_or("FFmpeg support check failed")?;
    if !current() { return Err("Recording publication authorization revoked"); }
    let after = replay_encoder_stamp(path);
    if before != after { return Err("FFmpeg changed during replay support check"); }
    Ok(before.filter(|_| !version.trim().is_empty()).map(|(executable, stamp)|
        ReplayEncoderKey { executable, stamp, version }))
}

#[cfg(any(target_os="linux",test))]
struct ReplayLedger{
    root:PathBuf,prefix:String,
    state:Mutex<ReplayLedgerState>,changed:std::sync::Condvar,
    // Set only under the ledger lock after the actual source fence. Cleanup
    // may observe this to skip a redundant stop, never to authorize a read.
    stop_committed: OnceLock<()>,
    software_inventory: Arc<ReplaySoftwareInventory>,
}
#[cfg(any(target_os = "linux", test))]
impl ReplayLedgerState {
    // Missing proof on an audio-authorized source is an unavailable window,
    // not equivalent to the explicitly video-only case.
    fn audio_window(&self,allow_stopped:bool)->Result<Option<ReplayAudioWindow>,&'static str>{
        #[cfg(test)]
        if let Some(window)=self.fixture_audio{return window.map(Some);}
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        if let Some(audio)=self.capture_audio.as_ref(){
            return audio.window(allow_stopped)?.map(Some).ok_or(REPLAY_AUDIO_REBUILDING);
        }
        let _=allow_stopped;
        Ok(None)
    }

    fn audio_rebuilding_observed(&self) -> bool {
        #[cfg(test)]
        if self.fixture_audio.is_some() { return self.fixture_audio_rejoining; }
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        if let Some(audio)=self.capture_audio.as_ref() { return audio.rebuilding(); }
        false
    }

    // A pending audio edge can be frozen only under this exact episode and
    // must reach the full requested PTS before the video seal is issued.
    fn audio_admission(&self,begin:u64,end:u64,requested:u64,live_edge:bool,allow_stopped:bool)->Result<Option<u64>,&'static str>{
        let Some(window)=self.audio_window(allow_stopped)? else{return Ok(None)};
        let origin=self.source_pts.map(|(first,_)|first).ok_or("Replay audio source clock unavailable")?;
        if !window.covers(origin,begin,end,requested,live_edge){
            return Err(REPLAY_AUDIO_REBUILDING);
        }
        Ok((!window.covers(origin,begin,end,requested,false)).then_some(window.generation))
    }

    // A stopped/failed ledger still contains immutable closed receipts.
    // Do not erase those receipts (a previously accepted job may hold them),
    // but never present them as current live source or current ready duration.
    fn live_projection(&self) -> bool {
        !self.source_stopped && !self.ended && self.error.is_none() && self.capture_wake_current()
    }

    fn fresh_live_projection(&self, now: Instant) -> bool {
        self.live_projection() && self.last_frame.is_some_and(|seen|
            now.checked_duration_since(seen).is_some_and(|age|age<=Duration::from_millis(MAX_CAPTURE_GAP_MS)))
    }

    fn capture_wake_current(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.capture_wake.map_or(cfg!(test), |wake| wake.ensure_current().is_ok()) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { true }
    }
}
#[cfg(any(target_os="linux",test))]
fn csv_ms(s:&str)->Option<u64>{
    let v=s.parse::<f64>().ok()?;
    (v.is_finite()&&v>=0.0&&v<1e12).then(||(v*1000.0).round() as u64)
}
#[cfg(any(target_os="linux",test))]
impl ReplayLedger{
    fn new(root:PathBuf,prefix:String)->Self{
        Self{root,prefix,state:Mutex::new(ReplayLedgerState::default()),changed:std::sync::Condvar::new(),
            stop_committed: OnceLock::new(), software_inventory: Arc::new(ReplaySoftwareInventory::default())}
    }
    fn fail(&self,why:&'static str){
        let mut s=self.state.lock().unwrap_or_else(|e|e.into_inner());s.error.get_or_insert(why);s.ended=true;self.changed.notify_all();
    }
    fn finish(&self){self.state.lock().unwrap_or_else(|e|e.into_inner()).ended=true;self.changed.notify_all();}
    fn commit_source_stop(&self, state: &mut ReplayLedgerState) {
        state.source_stopped = true;
        let _ = self.stop_committed.set(());
        self.changed.notify_all();
    }
    fn stop_source(&self) {
        // The ring-drop worker must not take the ledger lock again just to
        // repeat the ordinary-cover fence while a user confirms that offer.
        if self.stop_committed.get().is_some() { return; }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.commit_source_stop(&mut state);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn bind_capture_wake(&self, wake: super::recording_audio::WakeFence) -> Result<(), &'static str> {
        let mut s = self.state.lock().map_err(|_| "Replay ledger unavailable")?;
        if s.ended || s.source_stopped || s.error.is_some() || s.capture_wake.is_some() {
            return Err("Replay source cannot be reassigned");
        }
        s.capture_wake = Some(wake);
        Ok(())
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    fn bind_capture_audio(&self,audio:screencopy::ReplayAudioReadback)->Result<(),&'static str>{
        let mut s=self.state.lock().map_err(|_|"Replay ledger unavailable")?;
        if s.ended||s.source_stopped||s.error.is_some()||s.capture_audio.is_some()||s.source_pts.is_some(){
            return Err("Replay game audio source cannot be reassigned");
        }
        s.capture_audio=Some(audio);
        Ok(())
    }
    fn healthy(&self)->bool{self.state.lock().is_ok_and(|s|!s.ended&&s.error.is_none()&&s.capture_wake_current())}
    fn failure_reason(&self) -> Option<&'static str> {
        self.state.lock().ok().and_then(|s| s.error.or_else(||
            (!s.source_stopped && !s.capture_wake_current())
                .then_some("Replay source crossed suspend or wake generation")))
    }

    fn remember_source(state: &mut ReplayLedgerState, at: Instant, ms: u64) {
        state.last_frame = Some(at);
        state.latest_ms = ms;
        state.accepted_source_ms.push_back(ms);
        state.source_arrivals.push_back((at, ms));
        while state.accepted_source_ms.len() > MAX_SOURCE_SAMPLES
            || state.accepted_source_ms.front().is_some_and(|&oldest|
                ms.saturating_sub(oldest) > SOURCE_HISTORY_MS)
        {
            state.accepted_source_ms.pop_front();
        }
        while state.source_arrivals.len() > MAX_SOURCE_SAMPLES
            || state.source_arrivals.front().is_some_and(|&(seen, source_ms)|
                at.saturating_duration_since(seen) > Duration::from_secs(2)
                    || ms.saturating_sub(source_ms) > SOURCE_HISTORY_MS)
        {
            state.source_arrivals.pop_front();
        }
    }
    // Source time is the compositor's monotonic commit PTS; local receipt time
    // is used only to detect a stalled producer, never as the mux timestamp.
    fn note_source_frame(&self,at:Instant,pts_ns:u64)->Result<(),&'static str>{
        let mut s=self.state.lock().map_err(|_|"Replay ledger unavailable")?;
        if s.error.is_some() || s.ended { return Err("Replay segment timeline closed"); }
        if !s.capture_wake_current() { return Err("Replay source crossed suspend or wake generation"); }
        if s.source_stopped {
            // A packet already fed just before the source fence can report
            // late. Do not advance proof, and let the producer drain normally.
            return Ok(());
        }
        if s.source_pts.is_none() && !s.accepted_source_ms.is_empty() {
            return Err("Replay source clock changed");
        }
        let (first,previous)=s.source_pts.unwrap_or((pts_ns,pts_ns));
        if pts_ns==0||s.source_pts.is_some_and(|_|pts_ns<=previous||pts_ns-previous>MAX_CAPTURE_GAP_MS*1_000_000) {
            s.error=Some("Replay source PTS discontinuity");s.ended=true;self.changed.notify_all();
            return Err("Replay source PTS discontinuity");
        }
        s.source_pts=Some((first,pts_ns));
        s.origin.get_or_insert((at,SystemTime::UNIX_EPOCH));
        Self::remember_source(&mut s, at, (pts_ns - first) / 1_000_000);
        self.changed.notify_all();Ok(())
    }
    // Legacy wall-clock synthetic fixture, not a production timestamp source.
    // Actual ready-fence time, after successfully submitting that same frame.
    // Wallclock is used by FFmpeg's rawvideo demuxer. A clock step or large
    // real acquisition gap invalidates this interval rather than inventing
    // time by duplicating frames or stitching over the missing period.
    #[cfg(test)]
    fn note_frame(&self,at:Instant,wall:SystemTime)->Result<(),&'static str>{
        let mut s=self.state.lock().unwrap_or_else(|e|e.into_inner());
        if s.error.is_some()||s.ended||s.source_stopped||s.source_pts.is_some(){
            return Err("Replay segment timeline closed");
        }
        let (origin,wall_origin)=*s.origin.get_or_insert((at,wall));
        let elapsed=u64::try_from(at.saturating_duration_since(origin).as_millis()).unwrap_or(u64::MAX);
        let wall_elapsed=wall.duration_since(wall_origin).ok().and_then(|d|u64::try_from(d.as_millis()).ok());
        if s.last_frame.is_some_and(|previous|at<=previous||at.saturating_duration_since(previous).as_millis()>MAX_CAPTURE_GAP_MS as u128)
            || wall_elapsed.is_none_or(|w|w.abs_diff(elapsed)>TIMELINE_TOL_MS){
            s.error=Some("Replay frame timeline interrupted");s.ended=true;self.changed.notify_all();return Err("Replay frame timeline interrupted");
        }
        Self::remember_source(&mut s, at, elapsed);
        self.changed.notify_all();Ok(())
    }
    fn fail_zero_byte_segment(&self) -> &'static str {
        const EMPTY_SEGMENT: &str = "Replay stopped: storage quota or segment integrity error";
        if let Ok(mut state) = self.state.lock() {
            if state.source_stopped {
                return REPLAY_SOURCE_STOPPED;
            }
            state.error.get_or_insert(EMPTY_SEGMENT);
            state.ended = true;
            self.changed.notify_all();
            EMPTY_SEGMENT
        } else {
            "Replay ledger unavailable"
        }
    }

    fn read_closed_segment_stamp(&self, path: &Path) -> Result<TrimSourceStamp, &'static str> {
        if fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink() && meta.len() == 0)
        {
            return Err(self.fail_zero_byte_segment());
        }
        let stamp = TrimSourceStamp::read(path)?;
        if stamp.len == 0 {
            return Err(self.fail_zero_byte_segment());
        }
        Ok(stamp)
    }

    fn append_closed(&self,line:&str)->Result<(),&'static str>{
        match self.append_closed_until(line, Instant::now() + CLOSE_SOURCE_WAIT) {
            // The reader must still drain stdout after an intentional stop;
            // this row is discarded, not credited or reclassified as a fault.
            Err(REPLAY_SOURCE_STOPPED) => Ok(()),
            result => result,
        }
    }
    fn append_closed_until(&self,line:&str,until:Instant)->Result<(),&'static str>{
        let mut fields=line.trim_end_matches('\r').split(',');
        let name=fields.next().ok_or("Invalid replay segment receipt")?;
        let name=name.strip_prefix('"').and_then(|s|s.strip_suffix('"')).unwrap_or(name);
        let start=csv_ms(fields.next().ok_or("Invalid replay segment receipt")?).ok_or("Invalid replay start timestamp")?;
        let end=csv_ms(fields.next().ok_or("Invalid replay segment receipt")?).ok_or("Invalid replay end timestamp")?;
        if fields.next().is_some()||end<=start||!is_ring_segment_extension(Path::new(name)){return Err("Invalid replay segment receipt");}
        let index=name.strip_prefix(self.prefix.as_str()).and_then(|s|s.strip_suffix(".ts")).and_then(|s|s.parse::<u64>().ok()).ok_or("Foreign replay segment")?;
        // Only our exact basename, never an absolute path or another session.
        if name!=format!("{}{:06}.ts",self.prefix,index){return Err("Foreign replay segment");}
        let path=self.root.join(name);let stamp=self.read_closed_segment_stamp(&path)?;
        let mut state = self.state.lock().map_err(|_| "Replay ledger unavailable")?;
        let mut waited = false;
        let mut stamp_rechecked = false;
        loop {
            if state.error.is_some() || state.ended {
                return Err("Replay source ended before segment verification");
            }
            if !state.capture_wake_current() { return Err("Replay source crossed suspend or wake generation"); }
            if state.source_stopped { return Err(REPLAY_SOURCE_STOPPED); }
            if waited && Instant::now() >= until {
                return Err("Timed out verifying replay segment source");
            }
            if index != state.next_seq { return Err("Replay segment sequence changed"); }
            let origin = state.pts_origin.unwrap_or(start);
            let begin = start.checked_sub(origin).ok_or("Replay timestamp moved backwards")?;
            let finish = end.checked_sub(origin).ok_or("Replay timestamp moved backwards")?;
            if state.last_end.is_some_and(|previous|
                previous.abs_diff(begin) > SEGMENT_GAP_TOL_MS || finish <= previous)
            {
                return Err("Replay segment timing discontinuity");
            }
            if let (Some(&first), Some(&last)) = (
                state.accepted_source_ms.front(), state.accepted_source_ms.back(),
            ) {
                // Every adjacent accepted source pair passed the real gap gate.
                // Both boundaries must lie in that same, still-retained run.
                if begin < first || finish > last.saturating_add(TIMELINE_TOL_MS) {
                    return Err("Replay segment timing discontinuity");
                }
                if finish <= last {
                    if waited && !stamp_rechecked {
                        // Never block packet accounting on filesystem reads.
                        // Recheck sequence, authority and coverage again after
                        // reacquiring; another close or stop may have won.
                        drop(state);
                        if self.read_closed_segment_stamp(&path)? != stamp {
                            return Err("Replay closed segment changed during verification");
                        }
                        state = self.state.lock().map_err(|_| "Replay ledger unavailable")?;
                        stamp_rechecked = true;
                        continue;
                    }
                    state.next_seq = state.next_seq.checked_add(1)
                        .ok_or("Replay segment sequence exhausted")?;
                    state.pts_origin = Some(origin);
                    state.last_end = Some(finish);
                    state.closed.push_back(ClosedReplaySegment {
                        seq: index, start_ms: begin, end_ms: finish, path, stamp, closed_at: Instant::now(),
                    });
                    self.changed.notify_all();
                    return Ok(());
                }
            }
            // The encoder can close on a packet before its feed ACK reaches
            // note_source_frame(). Give that producer a bounded unlocked wait;
            // the window is never extended by another packet or spurious wake.
            let remaining = until.checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero()).ok_or("Timed out verifying replay segment source")?;
            let (next, _) = self.changed.wait_timeout(state, remaining)
                .map_err(|_| "Replay ledger unavailable")?;
            state = next;
            waited = true;
        }
    }
    fn admit(self:&Arc<Self>,seconds:u32)->Result<ReplayReadLease,&'static str>{self.admit_at(seconds,Instant::now())}
    fn admit_at(self:&Arc<Self>,seconds:u32,now:Instant)->Result<ReplayReadLease,&'static str>{
        self.admit_window(seconds, now, None)
    }
    fn admit_press(self: &Arc<Self>, seconds: u32, now: Instant, pressed_at: Instant)
        -> Result<ReplayReadLease, &'static str>
    {
        self.admit_window(seconds, now, Some(pressed_at))
    }
    fn admit_window(self:&Arc<Self>,seconds:u32,now:Instant,pressed_at:Option<Instant>)->Result<ReplayReadLease,&'static str>{
        let mut s=self.state.lock().unwrap_or_else(|e|e.into_inner());
        if !s.capture_wake_current() { return Err("Replay source crossed suspend or wake generation"); }
        if s.error.is_some()||s.ended||s.source_stopped||s.origin.is_none()||s.latest_ms==0||s.last_frame.is_none_or(|last|now.saturating_duration_since(last).as_millis()>MAX_CAPTURE_GAP_MS as u128){return Err("Replay has no live frame timeline yet");}
        if s.readers>=4{return Err("Replay save is busy");}
        if seconds==0{return Err("Empty replay interval");}
        let end = if let Some(press) = pressed_at {
            // Delayed delivery cannot include frames received after the press.
            // Both the original edge and current producer must still be fresh.
            let fresh = Duration::from_millis(MAX_CAPTURE_GAP_MS);
            let deadline = super::super::quick_access::chord_bridge::CAPTURE_ACK_LIMIT;
            if s.source_pts.is_none()
                || !now.checked_duration_since(press).is_some_and(|age| age <= deadline)
                || !s.last_frame.and_then(|seen| now.checked_duration_since(seen)).is_some_and(|age| age <= fresh)
            {
                return Err("Replay has no live frame timeline yet");
            }
            s.source_arrivals.iter().rev().find(|&&(seen, _)| seen <= press)
                .filter(|&&(seen, ms)| press.checked_duration_since(seen).is_some_and(|age| age <= fresh)
                    && ms > 0 && s.accepted_source_ms.contains(&ms))
                .map(|&(_, ms)| ms).ok_or("Replay has no live frame timeline yet")?
        } else if s.source_pts.is_some() {
            // The direct save action obtains its cutoff before taking the
            // ledger lock. A newer compositor frame may win that lock first;
            // neither its arrival nor a matching future segment close grants
            // that pre-existing request a later endpoint.
            let fresh = Duration::from_millis(MAX_CAPTURE_GAP_MS);
            s.source_arrivals.iter().rev().find(|&&(seen, _)| seen <= now)
                .filter(|&&(seen, ms)| now.checked_duration_since(seen).is_some_and(|age| age <= fresh)
                    && ms > 0 && s.accepted_source_ms.contains(&ms))
                .map(|&(_, ms)| ms).ok_or("Replay has no live frame timeline yet")?
        } else { s.latest_ms }; // Legacy wall-clock synthetic fixtures only.
        let requested = u64::from(seconds.min(DEFAULT_CLIP_DURATION_SECS)) * 1000;
        let wanted = end.saturating_sub(requested);
        // An admitted press keeps its exact cutoff (possibly still awaiting
        // one close). Only the beginning may shrink to the continuous suffix;
        // a later close cannot extend it across an unproved gap.
        let begin = if s.closed.is_empty() {
            if s.next_seq != 0 || s.last_end.is_some()
                || end > u64::from(LIVE_SEGMENT_SECS) * 1000 {
                return Err("Replay has not closed a segment");
            }
            wanted
        } else {
            // Retain the existing last-close gate on a shortened initial ring.
            if s.closed.front().is_some_and(|first| end.saturating_sub(first.start_ms) < requested
                && proved_closed_replay_end(&s).is_none_or(|sealed| sealed <= first.start_ms)) {
                return Err("Replay has not closed a segment");
            }
            replay_closed_suffix_begin(&s, end, requested)
                .ok_or("Replay has not closed a segment")?
        };
        if end <= begin { return Err("Replay has not closed a segment"); }
        let pending_audio_generation=s.audio_admission(begin,end,requested,true,false)?;
        // Rejoining does not grant a save based only on the live edge.
        // The same current episode must already retain a full closed window
        // before a new request can be admitted; existing tickets are unchanged.
        if s.audio_window(false)?.is_some_and(|window|window.generation!=0)
            && current_recently_closed_replay_ms(&s)<u64::from(DEFAULT_CLIP_DURATION_SECS)*1000
        { return Err(REPLAY_AUDIO_REBUILDING); }
        // Keep the previously sealed/deduplicated tail ownership. If the exact
        // cut still awaits a close, the worker claims its proved segment later.
        if let Some((index, segment)) = s.closed.iter().enumerate().rev()
            .find(|(_, segment)| segment.start_ms < end)
            && proved_replay_segment_end(&s, index) >= end
            && s.saved_replay_segments.contains(&segment.seq)
        {
            return Err(REPLAY_SEGMENT_REQUESTED);
        }
        // Freeze actual compositor video samples for the exact half-open
        // request. Future frames/segment closures can prove the bytes, but
        // cannot move these endpoints or manufacture a missing tail.
        let coverage = if s.source_pts.is_some() {
            Some(replay_source_coverage(&s, begin, end).ok_or("Replay source coverage expired")?)
        } else { None };
        s.readers+=1;
        let ticket = Arc::new(ReplayReadTicket {
            source: Arc::downgrade(self), begin, end,
            pending_audio_generation,
            deadline: OnceLock::new(),
            seal: Mutex::new(None),
        });
        Ok(ReplayReadLease { ledger:self.clone(), begin, end, ticket:Some(ticket), coverage, #[cfg(test)] sealed:None })
    }
    #[cfg(test)]
    fn seal_closed_prefix(self:&Arc<Self>)->Result<ReplayReadLease,&'static str>{
        let mut state=self.state.lock().map_err(|_|"Replay ledger unavailable")?;
        if state.error.is_some()||state.ended||state.source_stopped||state.readers>=4
            || state.last_frame.is_none_or(|seen|seen.elapsed().as_millis()>MAX_CAPTURE_GAP_MS as u128){
            return Err("No healthy current replay interval to seal");
        }
        let end=proved_closed_replay_end(&state).ok_or("Replay has not closed a segment")?;
        let closed=proved_replay_spans(&state);
        let begin=replay_closed_suffix_begin(&state,end,u64::from(DEFAULT_CLIP_DURATION_SECS)*1000)
            .ok_or("Replay has not closed a segment")?;
        let frozen=select_replay_span(&closed,begin,end)?.ok_or("Replay interval has not closed")?;
        state.readers+=1;
        Ok(ReplayReadLease { ledger:self.clone(), begin, end, ticket:None, coverage:None, sealed:Some(frozen) })
    }
}
// FFmpeg segment CSV can report the last millisecond before the next
// source frame (e.g. 31999 for a half-open boundary at 32000). The CSV
// receipt, raw last_end and admission tolerances remain untouched. A 1ms
// exclusive boundary is allowed only when this ledger still holds evidence
// of the actual adjacent monotonic source samples on both sides.
#[cfg(any(target_os="linux",test))]
fn proved_replay_segment_end(state:&ReplayLedgerState,index:usize)->u64{
    let segment=&state.closed[index];
    let raw=segment.end_ms;
    if state.source_pts.is_none() { return raw; } // wall-time test fixtures are not native proof
    let Some(next)=raw.checked_add(1).filter(|&next|next<=state.latest_ms) else{return raw;};
    let at=state.accepted_source_ms.partition_point(|&ms|ms<raw);
    // Retain an earlier sample inside this exact fragment; a pruned source
    // prefix is not evidence that no sample occurred at the raw endpoint.
    let Some(previous)=at.checked_sub(1).and_then(|i|state.accepted_source_ms.get(i)) else{return raw;};
    if *previous<segment.start_ms || state.accepted_source_ms.get(at)!=Some(&next) {return raw;}
    if let Some(right)=state.closed.get(index+1) {
        if segment.seq.checked_add(1)!=Some(right.seq)||right.start_ms!=next {return raw;}
    } else if segment.seq.checked_add(1)!=Some(state.next_seq) {return raw;}
    next
}

#[cfg(any(target_os="linux",test))]
fn proved_closed_replay_end(state:&ReplayLedgerState)->Option<u64>{
    let index=state.closed.len().checked_sub(1)?;
    let raw=state.last_end?;
    if state.closed[index].end_ms!=raw{return None;}
    Some(proved_replay_segment_end(state,index).min(state.latest_ms))
}

#[cfg(any(target_os="linux",test))]
fn proved_replay_spans(state:&ReplayLedgerState)->std::collections::VecDeque<ClosedReplaySegment>{
    // Derived copies are frozen under the same ledger lock as their PTS
    // proof; never extend the raw receipt or re-read live proof after sealing.
    state.closed.iter().enumerate().map(|(index,raw)|{
        let mut span=raw.clone();span.end_ms=proved_replay_segment_end(state,index);span
    }).collect()
}

#[cfg(any(target_os="linux",test))]
fn recent_closed_replay_end(state: &ReplayLedgerState) -> Option<u64> {
    let end = proved_closed_replay_end(state)?;
    // A live producer can still deliver frames while segment receipts stall.
    // A whole open segment plus the source gap budget is the same maximum
    // age allowed by the covered tail; older evidence is not a recent clip.
    (state.latest_ms.saturating_sub(end)
        <= u64::from(LIVE_SEGMENT_SECS) * 1000 + MAX_CAPTURE_GAP_MS).then_some(end)
}

#[cfg(any(target_os="linux",test))]
fn current_recently_closed_replay_ms(state: &ReplayLedgerState) -> u64 {
    if !state.live_projection() || recent_closed_replay_end(state).is_none() { return 0; }
    current_closed_replay_ms(state)
}

// CSV tolerance admits slightly misaligned close receipts to the ring. It
// does not prove video for the hole between them. Callers pass a proved end,
// including the existing exact +1ms compositor witness where applicable.
#[cfg(any(target_os="linux",test))]
fn replay_fragments_join(left: &ClosedReplaySegment, proved_end: u64,
    right: &ClosedReplaySegment) -> bool {
    left.seq.checked_add(1) == Some(right.seq)
        && left.start_ms < right.start_ms
        && proved_end.checked_sub(right.start_ms).is_some_and(|overlap| overlap <= SEGMENT_GAP_TOL_MS)
}

#[cfg(any(target_os="linux",test))]
fn replay_closed_suffix_begin(state: &ReplayLedgerState, end: u64, requested: u64) -> Option<u64> {
    let mut i = state.closed.iter().rposition(|s| s.start_ms < end)?;
    let end_proof = proved_replay_segment_end(state, i);
    // A known interior hole cannot later close. Only the current, not-yet-
    // closed right edge can await a new receipt for its original cutoff.
    if end_proof <= state.closed[i].start_ms || (end_proof < end && i + 1 < state.closed.len()) {
        return None;
    }
    let wanted = end.saturating_sub(requested);
    while i > 0 && state.closed[i].start_ms > wanted {
        let prev = &state.closed[i-1];
        if !replay_fragments_join(prev, proved_replay_segment_end(state, i-1), &state.closed[i]) {
            break;
        }
        i -= 1;
    }
    Some(wanted.max(state.closed[i].start_ms))
}

#[cfg(any(target_os="linux",test))]
fn current_closed_replay_ms(state: &ReplayLedgerState) -> u64 {
    let Some(end) = proved_closed_replay_end(state) else { return 0; };
    let requested = u64::from(DEFAULT_CLIP_DURATION_SECS) * 1000;
    let Some(begin) = replay_closed_suffix_begin(state, end, requested) else { return 0; };
    if state.audio_admission(begin,end,requested,false,false).is_err(){return 0;}
    end.saturating_sub(begin).min(requested)
}

#[cfg(any(target_os="linux",test))]
#[derive(Debug, PartialEq, Eq)]
struct ReplaySourceCoverage { pts_ms:Box<[u64]> }

/// A frozen half-open video cut must have real adjacent presentations,
/// including both edges. This also fences the export from malformed or
/// stale coverage passed independently of the live producer's gap gate.
#[cfg(any(target_os="linux",test))]
fn replay_pts_span_valid(pts:&[u64],begin:u64,end:u64)->bool {
    let (Some(&first),Some(&last))=(pts.first(),pts.last()) else{return false;};
    end>begin && first>=begin && last<end
        && first-begin<=MAX_CAPTURE_GAP_MS && end-last<=MAX_CAPTURE_GAP_MS
        && pts.windows(2).all(|pair|pair[1].checked_sub(pair[0])
            .is_some_and(|gap|gap>0 && gap<=MAX_CAPTURE_GAP_MS))
}
#[cfg(any(target_os="linux",test))]
fn replay_source_coverage(state:&ReplayLedgerState,begin:u64,end:u64)->Option<ReplaySourceCoverage>{
    if end<=begin || *state.accepted_source_ms.front()?>begin
        || *state.accepted_source_ms.back()?<end {return None;}
    // Freeze each real compositor presentation, not just the endpoints and
    // count. A later close, scope change, or quota eviction cannot rewrite it.
    let mut pts_ms=Vec::new();
    for ms in state.accepted_source_ms.iter().copied().filter(|&ms|ms>=begin&&ms<end) {
        if pts_ms.last().is_some_and(|&previous|ms<=previous){return None;}
        pts_ms.push(ms);
    }
    replay_pts_span_valid(&pts_ms,begin,end).then(||ReplaySourceCoverage{pts_ms:pts_ms.into_boxed_slice()})
}

#[cfg(any(target_os="linux",test))]
struct ReplayReadLease {
    ledger:Arc<ReplayLedger>, begin:u64, end:u64, ticket:Option<Arc<ReplayReadTicket>>,
    coverage:Option<ReplaySourceCoverage>,
    #[cfg(test)]
    sealed:Option<Vec<ClosedReplaySegment>>,
}

#[cfg(any(target_os="linux",test))]
#[derive(Debug)]
struct ReplayReadSeal {
    sealed_at: Instant,
    segments: Vec<ClosedReplaySegment>,
}

#[cfg(any(target_os="linux",test))]
#[derive(Debug)]
struct ReplayReadTicket {
    source: std::sync::Weak<ReplayLedger>,
    begin: u64,
    end: u64,
    // Only populated for a short, still-in-flight ordinary PCM edge.
    // Complete admitted audio windows need no mutable sound state later.
    pending_audio_generation:Option<u64>,
    // The existing read wait owns this absolute deadline. A queued worker
    // that has not started its read cannot establish an exception at cover.
    deadline: OnceLock<Instant>,
    seal: Mutex<Option<ReplayReadSeal>>,
}

#[cfg(any(target_os="linux",test))]
impl ReplayReadTicket {
    // Both the worker and the cover use this proof under the ledger lock.
    // A worker that already copied its segments keeps the same immutable proof
    // even after releasing the ring pin. No re-selection is allowed at cover.
    fn proved_segments(&self, state: &ReplayLedgerState, cutoff: Instant)
        -> Result<Option<Vec<ClosedReplaySegment>>, &'static str>
    {
        if !state.capture_wake_current() { return Err("Replay source crossed suspend or wake generation"); }
        let deadline = *self.deadline.get().ok_or("No active replay read deadline")?;
        let mut seal = self.seal.lock().map_err(|_| "Replay seal unavailable")?;
        if let Some(frozen) = seal.as_ref() {
            return if frozen.sealed_at <= cutoff && frozen.sealed_at < deadline {
                Ok(Some(frozen.segments.clone()))
            } else {
                Err("Replay seal missed its deadline")
            };
        }
        if let Some(generation)=self.pending_audio_generation {
            let window=match state.audio_window(state.source_stopped) {
                Ok(Some(window)) => window,
                // Temporary loss of proof can wait within the existing
                // deadline. Hard source loss fails this original ticket.
                Ok(None) | Err(REPLAY_AUDIO_REBUILDING) => return Ok(None),
                Err(reason) => return Err(reason),
            };
            if window.generation!=generation{return Err("Replay game audio continuity was interrupted");}
            let origin=state.source_pts.map(|(first,_)|first).ok_or("Replay audio source clock unavailable")?;
            if !window.covers(origin,self.begin,self.end,self.end-self.begin,false){return Ok(None);}
        }
        let Some(segments) = select_replay_span(&proved_replay_spans(state), self.begin, self.end)?
        else { return Ok(None); };
        let sealed_at = segments.iter().map(|s| s.closed_at).max().ok_or("Empty replay seal")?;
        if sealed_at > cutoff || sealed_at >= deadline {
            return Err("Replay seal missed its deadline");
        }
        *seal = Some(ReplayReadSeal { sealed_at, segments: segments.clone() });
        Ok(Some(segments))
    }
}
// An offer owns a pin on exactly the ledger ranges closed at the synchronous
// ordinary-cover edge. It owns no producer and cannot mint a second read.
#[cfg(target_os="linux")]
struct CoveredReplayOffer {
    scope: RecordingScope,
    expires: Instant,
    configured_mode: RecordingMode,
    ceiling: u64,
    budget: u64,
    audio: bool,
    permit: PublicationPermit,
    source: Option<(ReplayReadLease, Arc<tempfile::TempDir>)>,
}

// A weak witness observes the precise unconsumed offer; it cannot prolong a
// replay reader, restore a taken source, or authorize an export.
#[cfg(any(target_os="linux",test))]
pub(crate) struct CoveredReplaySourceWitness {
    scope: RecordingScope,
    expires: Instant,
    ticket: std::sync::Weak<ReplayReadTicket>,
}

#[cfg(any(target_os="linux",test))]
impl CoveredReplaySourceWitness {
    fn retained(scope: &RecordingScope, expires: Instant, ticket: Option<&Arc<ReplayReadTicket>>)
        -> Option<Self>
    {
        Some(Self { scope: scope.clone(), expires, ticket: Arc::downgrade(ticket?) })
    }

    pub(crate) fn same_source(&self, other: &Self) -> bool {
        self.scope == other.scope && self.expires == other.expires
            && self.ticket.ptr_eq(&other.ticket)
    }
}

#[cfg(target_os="linux")]
struct PreparedReplayExport {
    ffmpeg: PathBuf,
    probe: PathBuf,
    encoder: VideoEncoder,
    dir: PathBuf,
    quota: PublicationQuota,
}

#[cfg(any(target_os="linux",test))]
impl ReplayLedger {
    fn pin_covered_tail(self: &Arc<Self>, state: &mut ReplayLedgerState, cutoff: Instant,
        expires: Instant) -> Option<ReplayReadLease> {
        if !state.source_stopped || state.ended || state.error.is_some() || !state.capture_wake_current()
            || state.source_pts.is_none() || state.readers >= 4 || cutoff >= expires { return None; }
        let end = recent_closed_replay_end(state)?;
        // The overlay edge is synchronous. Copy only the closed suffix needed
        // for 30s, not the configured multi-hour ring or any media bytes.
        let requested=u64::from(DEFAULT_CLIP_DURATION_SECS)*1000;
        let last=state.closed.back()?;
        if state.saved_replay_segments.contains(&last.seq) {return None;}
        let mut spans=std::collections::VecDeque::new();
        let mut floor=end;
        for (index,raw) in state.closed.iter().enumerate().rev() {
            let proved_end=proved_replay_segment_end(state,index);
            if raw.start_ms>=floor || proved_end<floor || raw.closed_at>cutoff
                || spans.front().is_some_and(|right| !replay_fragments_join(raw, proved_end, right)) {break;}
            let mut segment=raw.clone();segment.end_ms=proved_end;
            spans.push_front(segment);floor=raw.start_ms;
            if end-floor>=requested {break;}
        }
        if spans.is_empty() {return None;}
        let begin=floor.max(end.saturating_sub(requested));
        // A cover can freeze previously complete PCM only; never wait for or
        // authorize a new sample, and never span the previous episode's gap.
        state.audio_admission(begin,end,requested,false,true).ok()?;
        let segments=spans.into_iter().collect();
        let coverage = replay_source_coverage(state,begin,end)?;
        let seal = ReplayReadSeal { sealed_at:cutoff, segments };
        let ticket = Arc::new(ReplayReadTicket { source:Arc::downgrade(self),begin,end,
            pending_audio_generation:None,deadline:OnceLock::from(expires),seal:Mutex::new(Some(seal)) });
        state.readers += 1;
        Some(ReplayReadLease { ledger:Arc::clone(self),begin,end,ticket:Some(ticket),
            coverage:Some(coverage),#[cfg(test)] sealed:None })
    }
}

#[cfg(any(target_os="linux",test))]
impl ReplayReadLease {
    // A shorter explicit duration may only narrow this *same* frozen prefix.
    fn restrict_cover_tail(&mut self, seconds:u32) -> Result<(), &'static str> {
        if seconds==0 {return Err("Empty replay interval");}
        let begin=self.begin.max(self.end.saturating_sub(u64::from(seconds.min(DEFAULT_CLIP_DURATION_SECS))*1000));
        if begin==self.begin {return Ok(());}
        let old=self.ticket.as_ref().ok_or("No sealed replay offer")?;
        let expires=*old.deadline.get().ok_or("No sealed replay offer")?;
        let state=self.ledger.state.lock().map_err(|_|"Replay ledger unavailable")?;
        if !state.source_stopped || state.error.is_some() || !state.capture_wake_current()
            || Instant::now()>=expires {return Err("Sealed replay offer expired");}
        let seal=old.seal.lock().map_err(|_|"Replay seal unavailable")?;
        let old=seal.as_ref().ok_or("No sealed replay offer")?;
        let segments=select_replay_span(&old.segments.iter().cloned().collect(),begin,self.end)?
            .ok_or("Replay interval has not closed")?;
        let coverage=replay_source_coverage(&state,begin,self.end).ok_or("Replay source coverage expired")?;
        let sealed_at=old.sealed_at;
        drop(seal);
        self.begin=begin;self.coverage=Some(coverage);
        self.ticket=Some(Arc::new(ReplayReadTicket{source:Arc::downgrade(&self.ledger),begin,end:self.end,
            pending_audio_generation:None,deadline:OnceLock::from(expires),seal:Mutex::new(Some(ReplayReadSeal{sealed_at,segments}))}));
        Ok(())
    }
}

#[cfg(target_os="linux")]
struct SealedManual {
    scope:RecordingScope, ticket:u64, expires:Instant,
    directory:Arc<tempfile::TempDir>, staging:PathBuf, output:PathBuf,
    max_bytes:u64, remaining:u64,
    // The only writer is synchronously fenced before this handle exists.
    // This worker only closes the encoder. It never exports or publishes.
    closed:std::thread::JoinHandle<Result<(TrimSourceStamp, ManualCaptureReceipt), &'static str>>,
}
// Identity comes from the actual last closed fragment returned by the read,
// not a guessed segment length or a timestamp at the button press. Workers
// with distinct cuts in the same fragment still share this one save claim.
#[cfg(any(target_os = "linux", test))]
struct ReplaySegmentSave {
    source: Arc<ReplayLedger>,
    seq: u64,
    linked: bool,
}

#[cfg(any(target_os = "linux", test))]
impl ReplaySegmentSave {
    fn claim(source: &Arc<ReplayLedger>, seq: u64) -> Result<Self, &'static str> {
        let mut state = source.state.lock().map_err(|_| "Replay ledger unavailable")?;
        if !state.closed.iter().any(|segment| segment.seq == seq) {
            return Err("Requested replay interval expired");
        }
        if !state.saved_replay_segments.insert(seq) {
            return Err(REPLAY_SEGMENT_REQUESTED);
        }
        Ok(Self { source: Arc::clone(source), seq, linked: false })
    }

    fn mark_linked(&mut self) {
        self.linked = true;
    }
}

#[cfg(any(target_os = "linux", test))]
impl Drop for ReplaySegmentSave {
    fn drop(&mut self) {
        if !self.linked {
            let mut state = self.source.state.lock().unwrap_or_else(|e| e.into_inner());
            state.saved_replay_segments.remove(&self.seq);
        }
    }
}

#[cfg(any(target_os="linux",test))]
impl Drop for ReplayReadLease{
    fn drop(&mut self){
        let mut s=self.ledger.state.lock().unwrap_or_else(|e|e.into_inner());s.readers=s.readers.saturating_sub(1);self.ledger.changed.notify_all();
    }
}
#[cfg(any(target_os="linux",test))]
fn select_replay_span(closed:&std::collections::VecDeque<ClosedReplaySegment>,begin:u64,end:u64)
->Result<Option<Vec<ClosedReplaySegment>>,&'static str>{
    if end<=begin{return Err("Empty replay interval");}
    if let Some(first)=closed.front() && first.start_ms>begin{return Err("Requested replay interval expired");}
    let selected:Vec<_>=closed.iter().filter(|s|s.end_ms>begin && s.start_ms<end).cloned().collect();
    if selected.is_empty()||selected.last().is_none_or(|s|s.end_ms<end){return Ok(None);}
    if selected[0].start_ms>begin||selected.windows(2).any(|w| !replay_fragments_join(&w[0], w[0].end_ms, &w[1])){
        return Err("Requested replay interval contains a gap");
    }
    Ok(Some(selected))
}
#[cfg(any(target_os="linux",test))]
impl ReplayReadLease{
    #[cfg(test)]
    fn shorter_sealed_tail(&self,seconds:u32)->Result<Self,&'static str>{
        let frozen=self.sealed.as_ref().ok_or("No sealed replay")?;
        let begin=self.begin.max(self.end.saturating_sub(u64::from(seconds)*1000));
        let selected=select_replay_span(&frozen.iter().cloned().collect(),begin,self.end)?
            .ok_or("Sealed replay has a gap")?;
        let mut state=self.ledger.state.lock().map_err(|_|"Replay ledger unavailable")?;
        if state.readers>=4{return Err("Replay save is busy");}
        state.readers+=1;
        Ok(Self { ledger:self.ledger.clone(), begin, end:self.end, ticket:None, coverage:None, sealed:Some(selected) })
    }
    #[cfg(test)]
    fn wait_closed(&self)->Result<Vec<ClosedReplaySegment>,&'static str>{
        self.wait_closed_while(&|| true)
    }

    fn wait_closed_while(&self, current: &impl Fn() -> bool)->Result<Vec<ClosedReplaySegment>,&'static str>{
        if !current() { return Err("Recording publication authorization revoked"); }
        #[cfg(test)]
        if let Some(frozen)=&self.sealed{return Ok(frozen.clone());}
        let ticket = self.ticket.as_ref().ok_or("No replay read ticket")?;
        let until = Instant::now() + Duration::from_secs(u64::from(LIVE_SEGMENT_SECS) + 4);
        let mut s=self.ledger.state.lock().unwrap_or_else(|e|e.into_inner());
        let until = *ticket.deadline.get_or_init(|| until);
        loop{
            if !current() { return Err("Recording publication authorization revoked"); }
            if let Some(error)=s.error{return Err(error);}
            let now = Instant::now();
            if let Some(segments)=ticket.proved_segments(&s,now)?{return Ok(segments);}
            if s.ended||s.source_stopped{return Err("Capture ended before requested replay interval sealed");}
            let Some(remaining)=until.checked_duration_since(now) else{return Err("Timed out waiting for replay segment seal");};
            let (next,timeout)=self.ledger.changed.wait_timeout(s,remaining.min(Duration::from_millis(100)))
                .unwrap_or_else(|e|e.into_inner());
            s=next;
            if timeout.timed_out() && Instant::now() >= until {
                return Err("Timed out waiting for replay segment seal");
            }
        }
    }
}

#[cfg(target_os = "linux")]
struct RingCapture {
    limits: Arc<Mutex<(usize, u64)>>,
    stop_flag: Arc<AtomicBool>,
    video: RecordingVideo,
    expected_audio: bool,
    started_unix_secs: u64,
    worker: Option<std::thread::JoinHandle<()>>,
    directory: Arc<tempfile::TempDir>,
    children: Arc<Mutex<Vec<Capture>>>,
    ledger:Arc<ReplayLedger>,
}

#[cfg(target_os = "linux")]
impl RingCapture {
    fn seal(&mut self)->bool {
        self.stop_flag.store(true,Ordering::Release);
        self.ledger.stop_source();
        if let Some(worker)=self.worker.take(){let _=worker.join();}
        let mut children=self.children.lock().unwrap_or_else(|e|e.into_inner());
        let mut ok=!children.is_empty();
        for mut child in children.drain(..){ok=child.finish() && ok;}
        ok
    }
    fn capture_readback(
        &self,
        exited_reason: fn() -> &'static str,
    ) -> Option<(RecordingReadbackPhase, u64)> {
        let mut children = self.children.try_lock().ok()?;
        let state = self.ledger.state.try_lock().ok()?;
        let result = if let Some(reason) = state.error {
            (RecordingReadbackPhase::Failed { reason }, 0)
        } else if !state.capture_wake_current() {
            (RecordingReadbackPhase::Failed { reason: "Replay source crossed suspend or wake generation" }, 0)
        } else if self.stop_flag.load(Ordering::Acquire) || state.source_stopped {
            (RecordingReadbackPhase::Stopping, 0)
        } else {
            let audio=if self.expected_audio { state.audio_window(false) } else { Ok(None) };
            match audio {
                Err(reason) if reason!=REPLAY_AUDIO_REBUILDING => (RecordingReadbackPhase::Failed {reason},0),
                _ if state.ended || children.is_empty() || !children.iter_mut().all(Capture::running) =>
                    (RecordingReadbackPhase::Failed {reason:exited_reason()},0),
                _ if state.last_frame.is_none() || !children.iter().all(Capture::ready) =>
                    (RecordingReadbackPhase::Starting,0),
                Err(REPLAY_AUDIO_REBUILDING) if self.expected_audio && state.audio_rebuilding_observed() =>
                    (RecordingReadbackPhase::RebuildingGameAudio,0),
                Err(_) => (RecordingReadbackPhase::Starting,0),
                Ok(None) if self.expected_audio => (RecordingReadbackPhase::Starting,0),
                // A new episode needs an actual closed 30s window. A source
                // without authorized audio is separately video-only.
                Ok(Some(window)) if window.generation!=0
                    && current_recently_closed_replay_ms(&state)<u64::from(DEFAULT_CLIP_DURATION_SECS)*1000 =>
                    (RecordingReadbackPhase::RebuildingGameAudio,0),
                _ if state.last_frame.is_none_or(|at| at.elapsed().as_millis() > u128::from(MAX_CAPTURE_GAP_MS)) =>
                    return None, // a stale video observation cannot certify health
                _ => (RecordingReadbackPhase::Healthy { started_unix_secs: self.started_unix_secs },
                    current_recently_closed_replay_ms(&state)),
            }
        };
        Some(result)
    }

    fn healthy(&self) -> bool {
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        // The process can remain alive while an old surface is being
        // closed or while its real timeline is stale. Running != ready.
        !self.stop_flag.load(Ordering::Acquire)
            && self.ledger.state.lock().is_ok_and(|state|state.fresh_live_projection(Instant::now()))
            && !children.is_empty() && children.iter_mut().all(Capture::running)
            && children.iter().all(Capture::ready)
    }

    fn terminal_failure(&self) -> Option<&'static str> {
        if let Some(reason) = self.ledger.failure_reason() { return Some(reason); }
        if self.stop_flag.load(Ordering::Acquire)
            || self.ledger.state.lock().ok()?.source_stopped { return None; }
        // CSV EOF alone disables admission but does not prove the producer's
        // terminal class. Let the bounded worker latch its real fault before
        // falling back to a confirmed exited child, rather than replace it.
        let mut children = self.children.try_lock().ok()?;
        (children.is_empty() || children.iter_mut().any(|child| !child.running()))
            .then(capture_exited_reason)
    }
}

#[cfg(target_os = "linux")]
fn finish_capture_set(children: &Mutex<Vec<Capture>>) {
    let mut guard = children.lock().unwrap_or_else(|e| e.into_inner());
    for mut child in guard.drain(..) { child.finish(); }
}

#[cfg(target_os = "linux")]
impl Drop for RingCapture {
    fn drop(&mut self) {
        let _ = self.seal();
    }
}

fn unavailable_reason() -> &'static str {
    i18n::t!("Recording backend unavailable on this device")
}

fn capture_exited_reason() -> &'static str {
    i18n::t!("Recording process exited unexpectedly")
}

/// Return the current UNIX timestamp in seconds.
pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Resolve `$XDG_CONFIG_HOME/aurora/recording.json` without touching Steam directories.
pub(crate) fn default_config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Some(base.join("aurora").join(RECORDING_CONFIG_FILENAME));
        }
    }
    directories::BaseDirs::new()
        .map(|d| d.config_dir().join("aurora").join(RECORDING_CONFIG_FILENAME))
}

/// Resolve `$XDG_DATA_HOME/aurora/recordings` without touching Steam directories.
pub(crate) fn default_recordings_dir() -> Option<PathBuf> {
    default_recording_data_root().as_deref().map(recordings_below_data_root)
}

fn recordings_below_data_root(base: &Path) -> PathBuf {
    base.join("aurora").join(RECORDINGS_DIR_NAME)
}

fn default_recording_data_root() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Some(base);
        }
    }
    directories::BaseDirs::new()
        .map(|d| d.data_dir().to_owned())
}

/// Start or retry the bounded off-thread capability check. Never run a tool
/// probe on a paint/admission thread, including when a worker cannot be started.
pub(crate) fn warm_backend_probe() {
    let cell = BACKEND_PROBE.get_or_init(|| Arc::new(Mutex::new(ProbeCell::default())));
    let Ok(mut state) = cell.try_lock() else { return };
    if !state.begin(Instant::now()) { return }
    drop(state);

    let bg = Arc::clone(cell);
    if std::thread::Builder::new().name("aurora-rec-probe".into()).spawn(move || {
        let found = detect_backends_sync();
        bg.lock().unwrap_or_else(|e| e.into_inner()).finish(Instant::now(), Ok(found));
    }).is_err() {
        cell.lock().unwrap_or_else(|e| e.into_inner())
            .finish(Instant::now(), Err("Unable to start recording support check"));
    }
}

/// Capability metadata for passive shortcut help. Do not start a backend
/// probe, construct the global recording manager, or scan clips from paint.
pub(crate) fn cached_clip_export_supported() -> bool {
    BACKEND_PROBE.get().and_then(|cell| cell.try_lock().ok()).is_some_and(|state| {
        state.fresh(Instant::now()).is_some_and(|result|
            result.as_ref().is_ok_and(|found| found.tools.paths().is_ok()))
    })
}

/// Project fresh metadata while holding only a try-lock; the caller selects
/// what to copy, so passive readiness need not clone encoder/tool paths.
fn project_fresh_backend_cache<T>(
    cell: &Mutex<ProbeCell>,
    project: impl FnOnce(&Result<BackendDiscovery, &'static str>) -> T,
) -> Option<T> {
    let guard = cell.try_lock().ok()?;
    guard.fresh(Instant::now()).map(project)
}

fn cached_backend_discovery() -> Option<Result<BackendDiscovery, &'static str>> {
    project_fresh_backend_cache(BACKEND_PROBE.get()?.as_ref(), Clone::clone)
}

fn checked_backend_discovery() -> Result<BackendDiscovery, &'static str> {
    warm_backend_probe();
    cached_backend_discovery().ok_or(i18n::t!("Checking recording support"))?
}

fn detect_backends_sync() -> BackendDiscovery {
    #[cfg(target_os = "linux")]
    {
        let tools = RecordingTools::inspect(find_recording_tool, probe_media_tool);
        let ffmpeg = find_executable_in_path("ffmpeg");
        build_native_discovery(tools, ffmpeg, native_capture_encoder_probe())
    }
    #[cfg(not(target_os = "linux"))]
    { BackendDiscovery::default() }
}

/// Only Linux ARM64 can offer the owner-scoped native Sway capture source.
/// Verified clip tooling and playback do not depend on a capture source.
#[cfg(target_os = "linux")]
fn native_capture_encoder_probe() -> Option<fn(&Path) -> Option<VideoEncoder>> {
    #[cfg(target_arch = "aarch64")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            && std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty())
        {
            Some(screencopy::probe_encoder)
        } else {
            None
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn build_native_discovery(
    tools: RecordingTools,
    ffmpeg: Option<PathBuf>,
    select_encoder: Option<impl FnOnce(&Path) -> Option<VideoEncoder>>,
) -> BackendDiscovery {
    let (recorder, unavailable_reason) = match (tools.paths(), select_encoder) {
        (Err(reason), _) => (None, BackendUnavailableReason::ProbeUnavailable(reason)),
        (Ok(_), None) => (None, BackendUnavailableReason::GameCaptureOnly),
        (Ok((bin, _)), Some(probe)) => match probe(bin) {
            Some(encoder) => (
                Some(RecorderBackend::NativeGameCaptureFfmpeg { ffmpeg: bin.to_owned(), encoder }),
                BackendUnavailableReason::Generic,
            ),
            None => (None, BackendUnavailableReason::ProbeUnavailable("Recording encoder check did not find a supported encoder")),
        },
    };
    BackendDiscovery { caps: BackendCaps { recorder, ffmpeg, unavailable_reason }, tools }
}

#[cfg(target_os = "linux")]
fn recheck_clip_export_tools() -> Result<RecordingTools, &'static str> {
    let tools = RecordingTools::inspect(find_recording_tool, probe_media_tool);
    if let Err(reason) = tools.paths() {
        if let Some(cell) = BACKEND_PROBE.get() {
            if let Ok(mut guard) = cell.try_lock() {
                guard.checked = None;
            }
        }
        warm_backend_probe();
        return Err(reason);
    }
    Ok(tools)
}

#[cfg(test)]
fn is_non_wlroots_desktop(xdg_current_desktop: &str) -> bool {
    xdg_current_desktop.split(':').any(|part| {
        let token = part.trim();
        token.eq_ignore_ascii_case("KDE")
            || token.eq_ignore_ascii_case("PLASMA")
            || token.eq_ignore_ascii_case("GNOME")
    })
}

#[cfg(test)]
fn detect_backends_with<F, G, E>(
    mut find_bin: F,
    mut has_gst_element: G,
    mut encoder_for: E,
    wayland_display: bool,
    is_wlroots: bool,
    is_non_wlroots_wayland: bool,
) -> BackendCaps
where
    F: FnMut(&str) -> Option<PathBuf>,
    G: FnMut(&Path, &str) -> bool,
    E: FnMut(&Path) -> Option<VideoEncoder>,
{
    let ffmpeg = find_bin("ffmpeg");
    let allow_wlroots = wayland_display && (is_wlroots || !is_non_wlroots_wayland);
    let wf_recorder = find_bin("wf-recorder");
    let wl_screenrec = find_bin("wl-screenrec");

    if allow_wlroots {
        if let Some(wf) = wf_recorder {
            return BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(wf)),
                ffmpeg,
                unavailable_reason: BackendUnavailableReason::Generic,
            };
        }
        if let Some(wls) = wl_screenrec {
            return BackendCaps {
                recorder: Some(RecorderBackend::WlScreenrec(wls)),
                ffmpeg,
                unavailable_reason: BackendUnavailableReason::Generic,
            };
        }
    }

    // Never use the native path to bypass non-wlroots portal selection.
    if wayland_display && is_wlroots && !is_non_wlroots_wayland
        && let Some(bin) = ffmpeg.as_ref()
        && let Some(encoder) = encoder_for(bin)
    {
        return BackendCaps { recorder: Some(RecorderBackend::NativeGameCaptureFfmpeg {
            ffmpeg: bin.clone(), encoder }), ffmpeg, unavailable_reason: BackendUnavailableReason::Generic };
    }

    let skipped_wlroots_bin =
        !allow_wlroots && is_non_wlroots_wayland && (wf_recorder.is_some() || wl_screenrec.is_some());

    let mut missing_pipewire = false;
    if let (Some(_), Some(gst_inspect)) = (
        find_bin("gst-launch-1.0"),
        find_bin("gst-inspect-1.0"),
    ) {
        // Probe pipewiresrc first so systems missing the PipeWire GStreamer plugin
        // short-circuit immediately without spawning redundant inspect processes.
        if !has_gst_element(&gst_inspect, "pipewiresrc") {
            missing_pipewire = true;
        } else {
            let mux = if ffmpeg.is_some() {
                "matroskamux"
            } else {
                "mp4mux"
            };
            let all_present = has_gst_element(&gst_inspect, "videoconvert")
                && has_gst_element(&gst_inspect, "x264enc")
                && has_gst_element(&gst_inspect, "filesink")
                && has_gst_element(&gst_inspect, mux);
            if all_present {
                return BackendCaps {
                    // A generic pipewiresrc can target a camera. Only display capture is authorized.
                    recorder: None,
                    ffmpeg,
                    unavailable_reason: BackendUnavailableReason::PortalSelectionRequired,
                };
            }
        }
    }

    let unavailable_reason = if skipped_wlroots_bin {
        BackendUnavailableReason::UnsupportedCompositor
    } else if missing_pipewire {
        BackendUnavailableReason::MissingPipeWirePlugin
    } else {
        BackendUnavailableReason::Generic
    };

    BackendCaps {
        recorder: None,
        ffmpeg,
        unavailable_reason,
    }
}

#[cfg(target_os = "linux")]
fn find_executable_in_path(binary: &str) -> Option<PathBuf> {
    find_recording_tool(binary).ok()
}

#[cfg(target_os = "linux")]
fn find_recording_tool(binary: &str) -> Result<PathBuf, MediaToolProblem> {
    use std::os::unix::fs::PermissionsExt;

    let mut candidates = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path_var));
    }
    for fallback in ["/usr/bin", "/usr/local/bin"] {
        let p = PathBuf::from(fallback);
        if !candidates.iter().any(|existing| existing == &p) {
            candidates.push(p);
        }
    }
    let mut problem = MediaToolProblem::Missing;
    for dir in candidates {
        let full = dir.join(binary);
        match fs::metadata(&full) {
            Ok(meta) if meta.is_file() && (meta.permissions().mode() & 0o111) != 0 => {
                return Ok(full);
            }
            Ok(meta) if meta.is_file() => problem = MediaToolProblem::PermissionDenied,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                problem = MediaToolProblem::PermissionDenied;
            }
            Err(error) if problem == MediaToolProblem::Missing &&
                !matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
            {
                problem = MediaToolProblem::Failed;
            }
            _ => {}
        }
    }
    Err(problem)
}

fn is_supported_clip_extension(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if name.is_empty() || name.starts_with('.') {
        return false;
    }
    let ext = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    ["mp4", "webm", "mkv"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// The concat demuxer accepts only our ASCII basenames, never a path or directive.
fn is_ring_segment_extension(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else { return false };
    let Some(stem) = name.strip_prefix("ring_").and_then(|n| n.strip_suffix(".ts")) else {
        return false;
    };
    let mut parts = stem.split('_');
    let (Some(session), Some(index), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !session.is_empty() && !index.is_empty()
        && session.bytes().all(|b| b.is_ascii_digit()) && index.bytes().all(|b| b.is_ascii_digit())
}

/// Reject any `..` component or symlink along `path` (or its existing ancestors)
/// and verify that `path` is a regular supported clip file.
pub(crate) fn validate_clip_source_no_symlinks(path: &Path) -> Result<PathBuf, &'static str> {
    validate_clip_file(path, is_supported_clip_extension(path))
}

// The trim-only TS allowance does not broaden quota pruning, normal playback, or the concat demuxer.
fn validate_clip_file(path: &Path, supported: bool) -> Result<PathBuf, &'static str> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(i18n::t!("Clip path must be absolute"));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(i18n::t!("Clip path must not traverse parent directories"));
        }
    }
    if !supported {
        return Err(i18n::t!("Unsupported clip file extension"));
    }

    // Walk every ancestor component to reject symlink directories/files.
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp.as_os_str());
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&cur).map_err(|_| i18n::t!("Clip file not found"))?;
        if meta.file_type().is_symlink() {
            return Err(i18n::t!("Symlink traversal rejected"));
        }
    }

    let meta = fs::symlink_metadata(path).map_err(|_| i18n::t!("Clip file not found"))?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
        return Err(i18n::t!("Clip source must be a non-empty regular file"));
    }
    Ok(path.to_path_buf())
}

/// Ensure `dir` exists as a real directory (not a symlink).
pub(crate) fn ensure_safe_directory(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() || dir.components().any(|c| c == Component::ParentDir) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid recordings path"));
    }
    let mut path = PathBuf::new();
    for comp in dir.components() {
        path.push(comp.as_os_str());
        if !matches!(comp, Component::Normal(_)) { continue; }
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => continue,
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsafe recording directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(e) = builder.create(&path)
            && e.kind() != io::ErrorKind::AlreadyExists { return Err(e); }
        let m = fs::symlink_metadata(&path)?;
        if !m.is_dir() || m.file_type().is_symlink() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsafe recording directory"));
        }
    }
    Ok(())
}

/// Load a [`RecordingConfig`] from `path`, clamping values and falling back to
/// defaults if missing or corrupt.
pub(crate) fn load_config_from(path: &Path) -> RecordingConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return RecordingConfig::default();
    };
    serde_json::from_str::<RecordingConfig>(&raw)
        .map(RecordingConfig::clamped)
        .unwrap_or_default()
}

/// Atomically persist `cfg` (clamped) to `path`.
pub(crate) fn save_config_to(path: &Path, cfg: &RecordingConfig) -> io::Result<()> {
    let clamped = cfg.clone().clamped();
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing parent directory for recording config",
        ));
    };
    ensure_safe_directory(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to write recording config through symlink",
        ));
    }

    use std::io::Write;
    let payload = serde_json::to_vec_pretty(&clamped)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&payload)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map(|_| ()).map_err(|error| error.error)
}

/// Prune oldest regular clip files in `dir` until total clip size is `<= max_bytes`.
/// Ignores symlinks and subdirectories. Returns the number of deleted files.
#[cfg(test)]
pub(crate) fn prune_storage_quota(dir: &Path, max_bytes: u64) -> io::Result<usize> {
    if !dir.exists() {
        return Ok(0);
    }
    let dir_meta = fs::symlink_metadata(dir)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recordings root is not a real directory",
        ));
    }

    let mut entries: Vec<(SystemTime, std::ffi::OsString, PathBuf, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !saved_recording_name(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(len);
        entries.push((modified, entry.file_name(), path, len));
    }

    if total_bytes <= max_bytes {
        return Ok(0);
    }

    // Oldest first; tie-break by filename for deterministic pruning.
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut pruned = 0usize;
    for (_, _, path, len) in entries {
        if total_bytes <= max_bytes {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => { total_bytes = total_bytes.saturating_sub(len); pruned += 1; }
            Err(e) if e.kind() == io::ErrorKind::NotFound => total_bytes = total_bytes.saturating_sub(len),
            Err(e) => return Err(e),
        }
    }
    Ok(pruned)
}

/// Prune oldest rolling ring-buffer segments so at most `max_segments` remain.
#[cfg(test)]
pub(crate) fn prune_ring_segments(ring_dir: &Path, max_segments: usize) -> io::Result<usize> {
    if !ring_dir.exists() {
        return Ok(0);
    }
    let dir_meta = fs::symlink_metadata(ring_dir)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ring buffer root is not a real directory",
        ));
    }
    let mut segments: Vec<(SystemTime, std::ffi::OsString, PathBuf)> = Vec::new();
    for entry in fs::read_dir(ring_dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_ring_segment_extension(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        segments.push((modified, entry.file_name(), path));
    }
    if segments.len() <= max_segments {
        return Ok(0);
    }
    segments.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = segments.len() - max_segments;
    let mut pruned = 0usize;
    for (_, _, path) in segments.into_iter().take(to_remove) {
        match fs::remove_file(&path) {
            Ok(()) => pruned += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e),
        }
    }
    Ok(pruned)
}

/// Prune oldest rolling ring-buffer segments until total segment bytes in
/// `ring_dir` are `<= max_bytes`. Ignores symlinks and hidden temp files.
#[cfg(test)]
pub(crate) fn prune_ring_storage_quota(ring_dir: &Path, max_bytes: u64) -> io::Result<usize> {
    if !ring_dir.exists() {
        return Ok(0);
    }
    let dir_meta = fs::symlink_metadata(ring_dir)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ring buffer root is not a real directory",
        ));
    }
    let mut segments: Vec<(SystemTime, std::ffi::OsString, PathBuf, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry in fs::read_dir(ring_dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_ring_segment_extension(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(len);
        segments.push((modified, entry.file_name(), path, len));
    }
    if total_bytes <= max_bytes {
        return Ok(0);
    }
    segments.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut pruned = 0usize;
    for (_, _, path, len) in segments {
        if total_bytes <= max_bytes {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => { total_bytes = total_bytes.saturating_sub(len); pruned += 1; }
            Err(e) if e.kind() == io::ErrorKind::NotFound => total_bytes = total_bytes.saturating_sub(len),
            Err(e) => return Err(e),
        }
    }
    Ok(pruned)
}

/// Select the newest rolling ring-buffer segments in chronological order
/// (oldest -> newest) sufficient to cover `duration_secs`.
fn select_recent_ring_segments(ring_dir: &Path, duration_secs: u32) -> Vec<PathBuf> {
    let Ok(dir_meta) = fs::symlink_metadata(ring_dir) else {
        return Vec::new();
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(ring_dir) else {
        return Vec::new();
    };
    let mut segments: Vec<(SystemTime, std::ffi::OsString, PathBuf)> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_ring_segment_extension(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        segments.push((modified, entry.file_name(), path));
    }
    if segments.is_empty() {
        return Vec::new();
    }
    segments.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let needed = (duration_secs.div_ceil(RING_SEGMENT_SECS) as usize)
        .saturating_add(1)
        .max(1);
    let skip = segments.len().saturating_sub(needed);
    segments.into_iter().skip(skip).map(|(_, _, p)| p).collect()
}

pub(crate) fn format_duration_secs(secs: u32) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{rem:02}")
    } else {
        format!("{mins:02}:{rem:02}")
    }
}

/// Format a byte count for compact Media gallery metadata labels.
pub(crate) fn format_size_bytes(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const KIB: u64 = 1024;
    if bytes >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{} KB", bytes.div_ceil(KIB))
    } else {
        format!("{bytes} B")
    }
}

// Linux filesystems cap one filename component at 255 UTF-8 bytes. The
// range, optional collision number and MP4 extension are never shortened.
const TRIM_FILENAME_BYTES: usize = 255;

fn trimmed_filename(stem: &str, range: ClipTrimRangeMs, sequence: Option<u64>) -> String {
    let start = trim_seconds_text(range.start_ms);
    let end = trim_seconds_text(range.end_ms);
    let suffix = match sequence {
        Some(seq) => format!("_trim_{start}_{end}_{seq}.mp4"),
        None => format!("_trim_{start}_{end}.mp4"),
    };
    // Even the longest u64 endpoints and sequence leave ample stem space.
    let budget = TRIM_FILENAME_BYTES - suffix.len();
    let mut keep = stem.len().min(budget);
    while !stem.is_char_boundary(keep) { keep -= 1; }
    format!("{}{suffix}", &stem[..keep])
}

/// Build the sibling output path for a locally trimmed clip without overwriting
/// the source file.
fn trimmed_output_path(parent: &Path, source: &Path, range: ClipTrimRangeMs) -> Result<PathBuf, &'static str> {
    let stem = source
        .file_stem()
        .and_then(OsStr::to_str)
        .filter(|s| !s.is_empty() && !s.starts_with('.'))
        .ok_or_else(|| i18n::t!("Invalid clip filename"))?;
    // Exports are always MP4, even when the selected source is Matroska.
    // Re-budget each collision candidate for the actual full sequence suffix.
    for i in 0..128 {
        let sequence = (i != 0).then(|| CLIP_FILE_SEQ.fetch_add(1, Ordering::Relaxed));
        let path = parent.join(trimmed_filename(stem, range, sequence));
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(path),
            Ok(_) => continue,
            Err(_) => return Err(i18n::t!("Unable to inspect clip destination")),
        }
    }
    Err(i18n::t!("No unused clip filename available"))
}

const TRIM_FORMATS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,mpegts";

fn validate_trim_source(root: &Path, source: &Path) -> Result<PathBuf, &'static str> {
    let direct = source.parent() == Some(root);
    // Permit the actual replay writer's private shape, not arbitrary sibling or nested media.
    let replay = source.parent().is_some_and(|dir| {
        dir.parent() == Some(root.join(RING_SUBDIR_NAME).as_path())
            && dir.file_name().and_then(OsStr::to_str).and_then(|n| n.strip_prefix("session-"))
                .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric()))
            && is_ring_segment_extension(source)
    });
    if !direct && !replay { return Err(i18n::t!("Only Aurora recordings can be trimmed")); }
    let ts = source.file_name().and_then(OsStr::to_str).is_some_and(|n| !n.starts_with('.'))
        && source.extension().and_then(OsStr::to_str).is_some_and(|e| e.eq_ignore_ascii_case("ts"));
    validate_clip_file(source, is_supported_clip_extension(source) || ts)
}

/// File identity and content-change witness; no media bytes or paths are recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TrimSourceStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
}

impl TrimSourceStamp {
    pub(crate) fn read(path: &Path) -> Result<Self, &'static str> {
        validate_clip_file(path, true)?;
        let meta = fs::symlink_metadata(path).map_err(|_| i18n::t!("Clip file not found"))?;
        if !meta.is_file() || meta.len() == 0 { return Err(i18n::t!("Clip source must be a non-empty regular file")); }
        Ok(Self {
            len: meta.len(), modified: meta.modified().map_err(|_| i18n::t!("Failed to trim clip locally"))?,
            #[cfg(unix)]
            unix: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn from_metadata(meta: &fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            return None;
        }
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            unix: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }

    fn same_file(self, other: Self) -> bool {
        #[cfg(unix)]
        { (self.unix.0, self.unix.1) == (other.unix.0, other.unix.1) }
        #[cfg(not(unix))]
        { self == other } // fail closed on an indistinguishable source
    }

    pub(crate) fn checked_output(self, source: &Path, output: &Path) -> Result<PathBuf, &'static str> {
        if output == source || Self::read(source)? != self {
            return Err(i18n::t!("Could not publish clip without overwriting media"));
        }
        let out = validate_clip_source_no_symlinks(output)?;
        if self.same_file(Self::read(&out)?) {
            return Err(i18n::t!("Could not publish clip without overwriting media"));
        }
        Ok(out)
    }
}

fn trim_duration_ms(source: &Path) -> Option<u64> {
    let mut open = fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    if let Some(ms) = open.open(source).ok()
        .and_then(|mut f| local::media_manager::clip_trim_limit_ms(&mut f)) {
        return Some(ms);
    }
    // Ring transport-stream segments need a container probe. Never assume a
    // nominal segment length: the final segment may be shorter.
    #[cfg(target_os = "linux")]
    {
        let probe = find_executable_in_path("ffprobe")?;
        let out = media_command(&probe).args(["-v", "error", "-protocol_whitelist", "file",
            "-format_whitelist", TRIM_FORMATS, "-show_entries", "format=duration",
            "-of", "default=noprint_wrappers=1:nokey=1", "-i"]).arg(source)
            .stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
        if !out.status.success() || out.stdout.len() > 64 { return None; }
        let us = u64::try_from(replay_timestamp_us(std::str::from_utf8(&out.stdout).ok()?.trim())?).ok()?;
        (us > 0 && us <= ClipTrimRangeMs::MAX_MS * 1000).then_some(us / 1000)
    }
    #[cfg(not(target_os = "linux"))]
    { None }
}

/// Verify the staged MP4 structure as a guard, not as a frame-coverage receipt.
/// A header-only MOV can carry a valid duration but has no playable media.
fn staged_mp4_ready(file: &mut fs::File) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Some(len) = file.metadata().ok().map(|m| m.len()) else { return false; };
    let (mut pos, mut brand, mut data) = (0u64, false, false);
    for _ in 0..256 {
        if pos == len { break; }
        let mut header = [0u8; 8];
        if file.seek(SeekFrom::Start(pos)).is_err() || file.read_exact(&mut header).is_err() { return false; }
        let mut header_len = 8;
        let size = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            0 => len - pos,
            1 => {
                let mut wide = [0u8; 8];
                if file.read_exact(&mut wide).is_err() { return false; }
                header_len = 16;
                u64::from_be_bytes(wide)
            }
            size => u64::from(size),
        };
        let Some(end) = pos.checked_add(size) else { return false; };
        if size < header_len || end > len { return false; }
        brand |= &header[4..] == b"ftyp" && size >= header_len + 8;
        data |= &header[4..] == b"mdat" && size > header_len;
        pos = end;
    }
    pos == len && brand && data && local::media_manager::clip_duration_secs(file).is_some_and(|s| s > 0)
}

/// All diagnostics describe the operation, not private filenames or raw encoder output.
/// Command::output waits/reaps the child; callers explicitly select every stream.
fn mux_output(cmd: &mut std::process::Command, phase: &'static str, duration_secs: u32)
    -> Option<std::process::Output>
{
    match cmd.output() {
        Ok(out) if out.status.success() => Some(out),
        Ok(out) => {
            tracing::warn!(phase, codec = "stream-copy", requested_duration_secs = duration_secs,
                code = ?out.status.code(), "clip mux/validation exited unsuccessfully");
            None
        }
        Err(err) => {
            tracing::warn!(phase, codec = "stream-copy", requested_duration_secs = duration_secs,
                kind = ?err.kind(), "clip mux/validation did not complete");
            None
        }
    }
}

#[cfg(test)]
fn export_trim_in(root: &Path, source: &Path, before: TrimSourceStamp, target: &Path,
    render: impl FnOnce(fs::File) -> Result<(), &'static str>) -> Result<PathBuf, &'static str> {
    export_trim_with_publication(root,source,before,target,render,|staged|publish_trim(staged,source,before,target))
}
fn export_trim_with_publication(root:&Path,source:&Path,before:TrimSourceStamp,target:&Path,
    render:impl FnOnce(fs::File)->Result<(),&'static str>,
    publish:impl FnOnce(tempfile::NamedTempFile)->Result<PathBuf,&'static str>)->Result<PathBuf,&'static str>{
    if target.parent() != Some(root) || target == source || !is_supported_clip_extension(target) {
        return Err(i18n::t!("Could not publish clip without overwriting media"));
    }
    // The encoder receives only a duplicate of the newly-created output descriptor.
    // The .tmp sibling is never reopened by name for writing and is never indexed.
    let staged = tempfile::Builder::new().prefix(".trim-").suffix(".tmp").tempfile_in(root)
        .map_err(|_| i18n::t!("Cannot create a private export directory"))?;
    let clone = || staged.reopen().map_err(|_| i18n::t!("Failed to trim clip locally"));
    if TrimSourceStamp::read(source)? != before {
        return Err(i18n::t!("Clip source changed before export"));
    }
    render(clone()?)?;
    if staged.as_file().metadata().map_err(|_| i18n::t!("Failed to trim clip locally"))?.len() == 0 {
        return Err(i18n::t!("Trim produced an empty clip"));
    }
    if !staged_mp4_ready(&mut clone()?) {
        return Err(i18n::t!("This video can't be played"));
    }
    // Detect writeback errors before publishing a visible name. On failure the
    // private, same-directory temporary file is still owned by its drop guard.
    staged.as_file().sync_all().map_err(|_| i18n::t!("Failed to trim clip locally"))?;
    if TrimSourceStamp::read(source)? != before {
        return Err(i18n::t!("Clip source changed during export"));
    }
    publish(staged)
}
#[cfg(test)]
fn publish_trim(staged:tempfile::NamedTempFile,source:&Path,before:TrimSourceStamp,target:&Path)->Result<PathBuf,&'static str>{
    publish_trim_traced(staged,source,before,target,None)
}
fn publish_trim_traced(staged:tempfile::NamedTempFile,source:&Path,before:TrimSourceStamp,target:&Path,
    trace:Option<&OnceLock<PathBuf>>)->Result<PathBuf,&'static str>{
    if TrimSourceStamp::read(source)?!=before{return Err("Clip source changed before publication");}
    let stage=TrimSourceStamp::read(staged.path())?;
    // On failure the owned tempfile (including the one in PersistError) unlinks itself;
    // no existing destination is removed to make room for this publication.
    let persisted=staged.persist_noclobber(target);
    let same=TrimSourceStamp::read(target).is_ok_and(|out|out.same_file(stage)&&out.len==stage.len&&out.modified==stage.modified);
    // Persist can leave the final link even when cleanup is unsuccessful. If
    // this precise staged inode reached its destination, keep that exact path
    // on the original job. Never infer it from a latest/nearby filename.
    if same && let Some(trace)=trace{let _=trace.set(target.to_owned());}
    persisted.map_err(|_|i18n::t!("Could not publish clip without overwriting media"))?;
    if !same{return Err("Trim published file identity changed");}
    before.checked_output(source, target)
}

/// Resolve the standalone playback tool. Do not require a verifier,
/// compositor, or capture encoder merely to play an existing clip.
#[cfg(target_os = "linux")]
pub(crate) fn ffmpeg_binary() -> Option<PathBuf> {
    find_executable_in_path("ffmpeg")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RecordingUsage {
    pub saved_count: usize,
    pub saved_bytes: u64,
    pub ring_bytes: u64,
}

const USAGE_PROBE_REFRESH: Duration = Duration::from_secs(3);
const USAGE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const USAGE_SNAPSHOT_TTL: Duration = Duration::from_secs(6);
const USAGE_PROBE_UNAVAILABLE: &str = "Unable to read local recording usage";

// The settings readout needs positive evidence that the configured data base is
// available. Quota consumers keep their inventory semantics; both projections
// share one bounded scan, timeout, and retirement generation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RecordingUsageObservation {
    inventory: RecordingUsage,
    data_root_readable: bool,
}

impl RecordingUsageObservation {
    fn settings(self) -> Result<RecordingUsage, &'static str> {
        self.data_root_readable.then_some(self.inventory).ok_or(USAGE_PROBE_UNAVAILABLE)
    }
}

#[derive(Default)]
struct UsageProbe<T = RecordingUsage> {
    // Timeout revokes the right to publish, not ownership of the physical
    // worker slot. One replacement is possible while a retired read drains.
    workers: [Option<Instant>; 2],
    active: Option<usize>,
    last_finished: Option<Instant>,
    sample: Option<(Instant, T)>,
    unavailable: bool,
}

fn usage_within(now: Instant, since: Instant, limit: Duration) -> bool {
    now.checked_duration_since(since).is_some_and(|age| age < limit)
}

impl<T: Copy> UsageProbe<T> {
    fn retire(&mut self, now: Instant) {
        self.active = None;
        self.last_finished = Some(now);
        self.sample = None;
        self.unavailable = true;
    }

    fn begin(&mut self, now: Instant) -> Option<usize> {
        if let Some(slot) = self.active {
            if self.workers[slot].is_some_and(|started| usage_within(now, started, USAGE_PROBE_TIMEOUT)) {
                return None;
            }
            self.retire(now);
        }
        if self.last_finished.is_some_and(|at| usage_within(now, at, USAGE_PROBE_REFRESH)) {
            return None;
        }
        let slot = self.workers.iter().position(Option::is_none)?;
        self.workers[slot] = Some(now);
        self.active = Some(slot);
        self.unavailable = false;
        Some(slot)
    }

    fn finish(&mut self, slot: usize, now: Instant, value: Result<T, &'static str>) {
        let Some(started) = self.workers[slot].take() else { return };
        // A retired worker can release only its own slot. It cannot overwrite
        // a replacement or turn its timeout into a fresh measurement.
        if self.active != Some(slot) { return; }
        if let Ok(usage) = value && usage_within(now, started, USAGE_PROBE_TIMEOUT) {
            self.active = None;
            self.last_finished = Some(now);
            // Scan age begins at the first observation, not at delivery.
            self.sample = Some((started, usage));
        } else {
            self.retire(now);
        }
    }

    fn snapshot(&self, now: Instant) -> Option<Result<T, &'static str>> {
        if self.unavailable {
            return Some(Err(USAGE_PROBE_UNAVAILABLE));
        }
        self.sample.filter(|(started, _)| usage_within(now, *started, USAGE_SNAPSHOT_TTL))
            .map(|(_, usage)| Ok(usage))
    }
}

fn measure_usage_probe<T>(
    read: impl FnOnce() -> io::Result<T> + std::panic::UnwindSafe,
) -> Result<T, &'static str> {
    std::panic::catch_unwind(read).ok().and_then(Result::ok).ok_or(USAGE_PROBE_UNAVAILABLE)
}

fn existing_recording_directory(path: &Path) -> io::Result<bool> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(io::Error::other("Unsafe recording directory"));
    }
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c.as_os_str());
        if !matches!(c, Component::Normal(_)) { continue; }
        match fs::symlink_metadata(&current) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {},
            Ok(_) => return Err(io::Error::other("Unsafe recording directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn saved_recording_name(path: &Path) -> bool {
    // Use the same reserved-name filter as the gallery, including ASCII
    // case-insensitive .part/.tmp stems. None means all games and imports;
    // this is a filename check, not a requirement for an indexed asset.
    path.file_name()
        .is_some_and(|name| local::media_manager::recording_in_scope(name, None).is_some())
}
fn scan_saved_recordings(root: &Path, spend: &mut impl FnMut()->io::Result<()>) -> io::Result<RecordingUsage> {
    let mut usage = RecordingUsage::default();
    for entry in fs::read_dir(root)? {
        spend()?;
        let path = entry?.path();
        // Count the actual direct finished files, including unindexed files
        // left after a failed manifest commit. Private dot-stage, .part/.tmp
        // and the nested ring/work directories are not saved recordings.
        if !saved_recording_name(&path) { continue; }
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_file() && !meta.file_type().is_symlink() {
            usage.saved_count = usage.saved_count.checked_add(1).ok_or_else(||io::Error::other("Recording count overflow"))?;
            usage.saved_bytes = usage.saved_bytes.checked_add(meta.len()).ok_or_else(||io::Error::other("Recording usage overflow"))?;
        }
    }
    Ok(usage)
}

fn saved_recording_usage(root: &Path) -> io::Result<RecordingUsage> {
    saved_recording_usage_with_check(root, || Ok(()))
}

fn saved_recording_usage_with_check(root: &Path, check: impl Fn() -> io::Result<()>) -> io::Result<RecordingUsage> {
    scoped_recording_usage(root, InventoryScope::SavedOnly, 8192, check)
}

// Startup budgets protect permanent clips. Stale ring sessions belong to the
// separate inventory/recovery path, not to admission of a new capture.
#[cfg(any(target_os = "linux", test))]
fn capture_storage_remaining(root: &Path, ceiling: u64, check: impl Fn() -> io::Result<()>) -> io::Result<u64> {
    Ok(ceiling.saturating_sub(saved_recording_usage_with_check(root, check)?.saved_bytes))
}

fn recording_usage(root: &Path) -> io::Result<RecordingUsage> {
    recording_usage_with_check(root, || Ok(()))
}

fn recording_usage_with_check(root: &Path, check: impl Fn() -> io::Result<()>) -> io::Result<RecordingUsage> {
    scoped_recording_usage(root, InventoryScope::WithRing, 8192, check)
}

fn observe_recording_usage(root: &Path, data_root: Option<&Path>,
    check: impl Fn() -> io::Result<()>) -> io::Result<RecordingUsageObservation> {
    let inventory = recording_usage_with_check(root, &check)?;
    check()?;
    // A missing optional aurora/recordings leaf is empty only below a
    // verified, readable data base. Probe only first entry/EOF; never walk
    // unrelated names, collect metadata there, or create the directory.
    // Recheck after inventory: losing the base during a scan is not proof of 0 B.
    let data_root_readable = data_root.is_some_and(|base| {
        root.starts_with(base) && matches!(existing_recording_directory(base), Ok(true))
            && fs::read_dir(base).and_then(|mut entries| entries.next().transpose()).is_ok()
    });
    Ok(RecordingUsageObservation { inventory, data_root_readable })
}

#[derive(Clone, Copy)]
enum InventoryScope { SavedOnly, WithRing }

fn scoped_recording_usage(root: &Path, scope: InventoryScope, mut budget: usize,
    check: impl Fn() -> io::Result<()>) -> io::Result<RecordingUsage> {
    check()?;
    if !existing_recording_directory(root)? { return Ok(RecordingUsage::default()); }
    let mut spend = || {
        check()?;
        budget = budget.checked_sub(1).ok_or_else(|| io::Error::other("Recording inventory too large"))?;
        Ok::<(), io::Error>(())
    };
    let mut usage=scan_saved_recordings(root,&mut spend)?;
    check()?;
    if matches!(scope, InventoryScope::SavedOnly) { return Ok(usage); }
    let ring_root = root.join(RING_SUBDIR_NAME);
    if existing_recording_directory(&ring_root)? {
        for session in fs::read_dir(&ring_root)? {
            spend()?;
            let session = session?.path();
            if !session.file_name().and_then(OsStr::to_str).is_some_and(|n| n.starts_with("session-")) { continue; }
            if !fs::symlink_metadata(&session)?.is_dir() || !existing_recording_directory(&session)? { continue; }
            for entry in fs::read_dir(&session)? {
                spend()?;
                let path = entry?.path();
                if !is_ring_segment_extension(&path) { continue; }
                let meta = fs::symlink_metadata(&path)?;
                if meta.is_file() && !meta.file_type().is_symlink() {
                    usage.ring_bytes = usage.ring_bytes.checked_add(meta.len()).ok_or_else(||io::Error::other("Recording ring usage overflow"))?;
                }
            }
        }
    }
    Ok(usage)
}

/// Every saved-file publisher uses one worker-only lock keyed by the real
/// root. No inventory, encoder, digest, or namespace lock is taken by UI.
#[derive(Clone, Debug)]
pub(crate) struct PublicationQuota {
    root: PathBuf,
    current: Arc<AtomicU64>,
    admitted_total: u64,
    admitted_clip: u64,
}

impl PublicationQuota {
    fn new(root:PathBuf,current:Arc<AtomicU64>,admitted_total:u64,admitted_clip:u64)->Self{
        let admitted_total=admitted_total.min(current.load(Ordering::Acquire));
        Self { root,current,admitted_total,admitted_clip }
    }

    fn check(&self, used:u64, len:u64)->Result<(),&'static str>{
        check_publication_budget(used,len,self.admitted_total,self.current.load(Ordering::Acquire),self.admitted_clip)
    }

    fn publish<T>(&self, root:&Path, staged:&Path, stamp:TrimSourceStamp, target:&Path,
        permit:&PublicationPermit, source_current:impl Fn()->Result<(),&'static str>,
        action:impl FnOnce()->Result<T,&'static str>)->Result<T,&'static str>{
        let identity=publication_root(root)?;
        if publication_root(&self.root)?!=identity || target.parent()!=Some(root)
            || !saved_recording_name(target) || staged==target{
            return Err("Invalid recording publication destination");
        }
        #[cfg(target_os = "linux")]
        permit.advance_save_job(SaveJobPhase::WaitingToPublish);
        let lock=publication_root_lock(identity.lock_key())?;
        let _serial=lock.lock().map_err(|_|"Recording publication budget unavailable")?;
        // Locks are acquired only after encoding; both the current budget
        // and complete on-disk saved set are read under the root lock.
        if !permit.valid(){return Err("Recording publication authorization revoked");}
        source_current()?;
        validate_publication_stage(root,&identity,staged,stamp,target)?;
        let used=saved_recording_usage(root).map_err(|e|recording_io_reason(e,"Recording quota unavailable"))?.saved_bytes;
        self.check(used,stamp.len)?;
        // Publication may wait behind another export or a slow inventory.
        // Refresh exact source/stage/root identities and the current limit at
        // the one-shot boundary. An expired permit cannot claim the gate.
        source_current()?;
        validate_publication_stage(root,&identity,staged,stamp,target)?;
        self.check(used,stamp.len)?;
        permit.publish(||{
            // The permit's short claim is finished, not held over I/O. A
            // budget reduction observed before the physical publication
            // still rejects the job, with the same original job identity.
            if !permit.not_expired(){return Err("Recording publication authorization revoked");}
            source_current()?;
            // Re-read the actual final-file inventory at the last worker
            // boundary as well (for example a user could have moved a file
            // into the library while this job was verifying its source).
            let final_used=saved_recording_usage(root).map_err(|e|recording_io_reason(e,"Recording quota unavailable"))?.saved_bytes;
            validate_publication_stage(root,&identity,staged,stamp,target)?;
            self.check(final_used,stamp.len)?;
            if !permit.not_expired(){return Err("Recording publication authorization revoked");}
            action()
        })
    }
}

fn check_publication_budget(used:u64,len:u64,admitted_total:u64,current:u64,admitted_clip:u64)->Result<(),&'static str>{
    if len==0 || len>admitted_clip || used.checked_add(len).is_none_or(|total|total>admitted_total.min(current)){
        return Err("Recording storage limit reached");
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct RecordingPublicationRoot {
    canonical: PathBuf,
    #[cfg(unix)]
    device_inode: (u64,u64),
}

fn publication_root(root:&Path)->Result<RecordingPublicationRoot,&'static str>{
    const BAD:&str="Invalid recording publication directory";
    if !existing_recording_directory(root).map_err(|_|BAD)? {return Err(BAD);}
    let canonical=fs::canonicalize(root).map_err(|_|BAD)?;
    if !existing_recording_directory(&canonical).map_err(|_|BAD)? {return Err(BAD);}
    let meta=fs::symlink_metadata(root).map_err(|_|BAD)?;
    let checked=fs::symlink_metadata(&canonical).map_err(|_|BAD)?;
    if !meta.is_dir() || !checked.is_dir() || meta.file_type().is_symlink() || checked.file_type().is_symlink(){
        return Err(BAD);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // The established private root may be below a 0700 parent; reject
        // an independently writable or foreign directory without chmod.
        if meta.uid()!=unsafe{libc::geteuid()} || meta.mode()&0o022!=0
            || (meta.dev(),meta.ino())!=(checked.dev(),checked.ino()){return Err(BAD);}
        Ok(RecordingPublicationRoot{canonical,device_inode:(meta.dev(),meta.ino())})
    }
    #[cfg(not(unix))]
    {Ok(RecordingPublicationRoot{canonical})}
}

#[derive(Clone,Debug,PartialEq,Eq,PartialOrd,Ord)]
enum RecordingPublicationKey {
    #[cfg(unix)]
    Inode(u64,u64),
    #[cfg(not(unix))]
    Canonical(PathBuf),
}
impl RecordingPublicationRoot {
    fn lock_key(&self)->RecordingPublicationKey{
        #[cfg(unix)] {RecordingPublicationKey::Inode(self.device_inode.0,self.device_inode.1)}
        #[cfg(not(unix))] {RecordingPublicationKey::Canonical(self.canonical.clone())}
    }
}
fn publication_root_lock(root:RecordingPublicationKey)->Result<Arc<Mutex<()>>,&'static str>{
    type LockBook=std::collections::BTreeMap<RecordingPublicationKey,std::sync::Weak<Mutex<()>>>;
    static LOCKS:OnceLock<Mutex<LockBook>>=OnceLock::new();
    let mut locks=LOCKS.get_or_init(||Mutex::new(LockBook::new())).lock().map_err(|_|"Recording publication budget unavailable")?;
    if let Some(lock)=locks.get(&root).and_then(std::sync::Weak::upgrade){return Ok(lock);}
    locks.retain(|_,weak|weak.strong_count()>0);
    let lock=Arc::new(Mutex::new(()));
    locks.insert(root,Arc::downgrade(&lock));
    Ok(lock)
}

fn validate_publication_stage(root:&Path,identity:&RecordingPublicationRoot,staged:&Path,stamp:TrimSourceStamp,target:&Path)
    ->Result<(),&'static str>{
    const CHANGED:&str="Recording publication source or destination changed";
    if &publication_root(root)?!=identity || TrimSourceStamp::read(staged)?!=stamp {return Err(CHANGED);}
    let canonical=fs::canonicalize(staged).map_err(|_|CHANGED)?;
    let relative=canonical.strip_prefix(&identity.canonical).map_err(|_|CHANGED)?;
    // The stage must be in this root's private work namespace, never an
    // already-visible saved clip that could be double-counted or overwritten.
    if !relative.components().next().is_some_and(|part|matches!(part,Component::Normal(name) if
        name.to_str().is_some_and(|s|s.starts_with('.')))){return Err(CHANGED);}
    match fs::symlink_metadata(target){
        Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(()),
        _=>Err("Could not publish clip without overwriting media"),
    }
}

#[cfg(target_os="linux")]
struct CoveredRecordingScope {
    scope: RecordingScope,
    expires: Instant,
    background_replay: bool,
}

#[cfg(target_os = "linux")]
struct PendingRing {
    scope: RecordingScope,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Result<RingCapture, &'static str>>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl PendingRing {
    fn worker_exited(&self) -> bool {
        self.finished.load(Ordering::Acquire)
            || self.worker.as_ref().is_some_and(std::thread::JoinHandle::is_finished)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    fn take_result_nonblocking(&self) -> Option<Result<RingCapture, &'static str>> {
        self.result.try_lock().ok().and_then(|mut guard| guard.take())
    }

    fn take_result_blocking(&self) -> Option<Result<RingCapture, &'static str>> {
        self.result.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn join_if_exited(&mut self) {
        if self.worker.as_ref().is_some_and(std::thread::JoinHandle::is_finished)
            && let Some(handle) = self.worker.take()
        {
            let _ = handle.join();
        }
    }
}

/// Truthful retirement/quarantine state for a stopping ring or timed-out/cancelled
/// start worker. Blocks subsequent starts until actual worker exit without
/// spawning an unbounded waiter loop on `finished`.
#[cfg(target_os = "linux")]
struct RingStopping {
    stop_done: Option<Arc<AtomicBool>>,
    pending: Option<PendingRing>,
}

#[cfg(target_os = "linux")]
impl RingStopping {
    #[cfg(test)]
    fn from_signal(done: Arc<AtomicBool>) -> Self {
        Self { stop_done: Some(done), pending: None }
    }

    fn from_pending(pending: PendingRing) -> Self {
        pending.cancel();
        Self { stop_done: None, pending: Some(pending) }
    }

    fn cancel(&self) {
        if let Some(pending) = &self.pending {
            pending.cancel();
        }
    }

    fn is_retired(&self) -> bool {
        let stop_done = self.stop_done.as_ref().is_none_or(|d| d.load(Ordering::Acquire));
        let pending_done = self.pending.as_ref().is_none_or(|p| {
            p.worker_exited() && p.result.try_lock().is_ok_and(|g| g.is_none())
        });
        stop_done && pending_done
    }

    fn attach_ring_stop(&mut self, ring: RingCapture) -> Result<(), &'static str> {
        ring.stop_flag.store(true, Ordering::Release);
        let prev_done = self.stop_done.take();
        let wait_prev = prev_done.clone();
        let done = Arc::new(AtomicBool::new(false));
        let signal = done.clone();
        let spawn = std::thread::Builder::new().name("aurora-rec-ring-stop".into()).spawn(move || {
            struct SignalOnDrop(Arc<AtomicBool>);
            impl Drop for SignalOnDrop {
                fn drop(&mut self) { self.0.store(true, Ordering::Release); }
            }
            let _done = SignalOnDrop(signal);
            drop(ring);
            if let Some(prev) = wait_prev {
                while !prev.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        if spawn.is_err() {
            self.stop_done = prev_done;
            return Err("Unable to start replay stop worker");
        }
        self.stop_done = Some(done);
        Ok(())
    }

    fn poll(&mut self) {
        if self.stop_done.as_ref().is_some_and(|d| d.load(Ordering::Acquire)) {
            self.stop_done = None;
        }
        let mut late_ring = None;
        let mut retire_pending = false;
        if let Some(pending) = self.pending.as_mut() {
            pending.cancel();
            if let Some(Ok(ring)) = pending.take_result_nonblocking() {
                late_ring = Some(ring);
            }
            if pending.worker_exited() {
                if late_ring.is_none()
                    && let Some(Ok(ring)) = pending.take_result_blocking()
                {
                    late_ring = Some(ring);
                }
                pending.join_if_exited();
                retire_pending = true;
            }
        }
        if retire_pending {
            self.pending = None;
        }
        if let Some(ring) = late_ring {
            let _ = self.attach_ring_stop(ring);
        }
    }
}

#[cfg(target_os = "linux")]
fn publish_pending_ring_result(
    cancelled: &AtomicBool,
    grant: &CaptureGrant,
    deadline: Instant,
    now: Instant,
    result_slot: &Mutex<Option<Result<RingCapture, &'static str>>>,
    build: Result<RingCapture, &'static str>,
) -> bool {
    if cancelled.load(Ordering::Acquire) || !grant.valid() || now >= deadline {
        drop(build);
        return false;
    }
    let mut guard = result_slot.lock().unwrap_or_else(|e| e.into_inner());
    if cancelled.load(Ordering::Acquire) || !grant.valid() || now >= deadline {
        drop(guard);
        drop(build);
        return false;
    }
    *guard = Some(build);
    true
}

// The current source's first failure stays available to passive readback,
// but only ROOT may consume its single notification. No worker writes a
 // manager-global issue that can be inherited by another ring.
struct ScopedRingIssue {
    scope: RecordingScope,
    reason: &'static str,
    announced: bool,
}
impl ScopedRingIssue {
    fn take_notice(&mut self, expected: Option<&RecordingScope>) -> Option<&'static str> {
        if self.announced || expected != Some(&self.scope) { return None; }
        self.announced = true;
        Some(self.reason)
    }
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn manual_key_attempt_identity(scope:&RecordingScope,attempt:u64,current:u64,
    captured:Option<&RecordingScope>,running:Option<&RecordingScope>,authorized_video_only:bool)->bool{
    attempt!=0 && current==attempt && captured==Some(scope) && running==Some(scope) && authorized_video_only
}
#[test]
fn w52_manual_clip_key_capture_identity_rejects_same_second_new_attempt_or_audio(){
    let scope=RecordingScope{account:1,app_id:2,session:3,output:"synthetic".into()};
    let other=RecordingScope{output:"replacement".into(),..scope.clone()};
    assert!(manual_key_attempt_identity(&scope,4,4,Some(&scope),Some(&scope),true));
    assert!(!manual_key_attempt_identity(&scope,4,5,Some(&scope),Some(&scope),true));
    assert!(!manual_key_attempt_identity(&scope,0,0,Some(&scope),Some(&scope),true));
    assert!(!manual_key_attempt_identity(&scope,4,4,Some(&scope),Some(&other),true));
    assert!(!manual_key_attempt_identity(&scope,4,4,Some(&scope),None,true));
    assert!(!manual_key_attempt_identity(&scope,4,4,Some(&scope),Some(&scope),false));
}
/// Steam Game Recording manager owning config persistence, capture lifecycle,
/// segmented background ring-buffer capture, non-blocking save workers, local
/// disk quota enforcement, and local clip trimming.
pub(crate) struct RecordingManager {
    config: RecordingConfig,
    config_path: Option<PathBuf>,
    recordings_dir: Option<PathBuf>,
    quota_limit: Arc<AtomicU64>,
    state: RecordingState,
    active_output: Option<PathBuf>,
    active_staging: Option<PathBuf>,
    capture_dir: Option<Arc<tempfile::TempDir>>,
    backend_override: Option<BackendCaps>,
    /// Explicit background opt-in for this process. Never restored from disk.
    background_armed: bool,
    observed: Option<(RecordingScope, Instant)>,
    consent: Option<CaptureGrant>,
    // Duration witness only; this cannot arm capture or replace the live
    // lifecycle review, same-output return, deadline, or exclusive scope.
    reviewed_retention: Option<ReviewedRetention>,
    capture_scope: Option<RecordingScope>,
    // Passive reporting survives a failed start or asynchronous stop only
    // while the same trusted running/covered scope still exists.
    readback_scope: Option<(RecordingScope, RecordingMode)>,
    start_failure: Option<(RecordingScope, &'static str)>,
    ring_issue: Option<ScopedRingIssue>,
    pending_manual_start: Option<PendingManualStart>,
    pending_manual_close: Option<PendingManualClose>,
    // Monotonic process-local attempt identity. Wall-clock seconds, game ID
    // and output alone cannot distinguish two Manual segments.
    manual_attempt_serial:u64,
    recording_data_root: Option<PathBuf>,
    usage_probe: Arc<Mutex<UsageProbe<RecordingUsageObservation>>>,
    #[cfg(target_os = "linux")]
    pending_ring: Option<PendingRing>,
    #[cfg(target_os = "linux")]
    ring_stopping: Option<RingStopping>,
    async_save: Arc<Mutex<AsyncSaveStatus>>,
    #[cfg(target_os = "linux")]
    ring: Option<RingCapture>,
    #[cfg(target_os = "linux")]
    sealed_manual:Option<SealedManual>,
    #[cfg(target_os="linux")]
    cover_offer:Option<CoveredReplayOffer>,
    #[cfg(target_os = "linux")]
    covered:Option<CoveredRecordingScope>,
    #[cfg(target_os = "linux")]
    child: Mutex<Option<Capture>>,
    #[cfg(test)]
    fail_save_worker_spawn: bool,
}

#[cfg(target_os = "linux")]
extern "C" fn shutdown_recording() {
    // Static singletons do not get Drop on normal exit. If another thread is
    // still operating under the mutex, PR_SET_PDEATHSIG remains the backstop.
    let Some(global) = GLOBAL_MANAGER.get() else { return; };
    let Ok(mut mgr) = global.try_lock() else { return; };
    mgr.shutdown_capture_and_saves();
}

impl RecordingManager {
    /// Passive surfaces must not initialize/probe the backend on paint.
    pub(crate) fn try_global() -> Option<&'static Mutex<Self>> {
        GLOBAL_MANAGER.get()
    }

    /// Read-only veto for the game input picker. An uninitialized manager owns
    /// no in-process capture. External capture still needs separate live proof.
    #[cfg(any(test, target_os = "linux"))]
    pub(in crate::bigpicture) fn qam_input_route_idle() -> bool {
        Self::try_global().is_none_or(|m| m.try_lock().is_ok_and(|m| m.input_route_idle()))
    }

    #[cfg(any(test, target_os = "linux"))]
    fn input_route_idle(&self) -> bool {
        if !matches!(self.state, RecordingState::Idle) || self.background_armed
            || self.capture_scope.is_some() || self.pending_manual_start.is_some()
            || self.pending_manual_close.is_some() || self.active_output.is_some()
            || self.active_staging.is_some() || self.capture_dir.is_some()
        { return false; }
        #[cfg(target_os = "linux")]
        if self.pending_ring.is_some() || self.ring.is_some() || self.sealed_manual.is_some()
            || self.ring_stopping.as_ref().is_some_and(|stopping| !stopping.is_retired())
            || !self.child.try_lock().is_ok_and(|c| c.is_none())
        { return false; }
        self.async_save.try_lock().is_ok_and(|save| !save.has_active_save())
    }

    /// A passive Off summary may collapse duplicate information only when
    /// the manager can prove that no capture or publication is in flight.
    /// A missing scoped projection or an idle-looking pending ring is not
    /// this proof. Never initialize, probe, retire or wait here.
    pub(crate) fn confirmed_off_quiet(&self) -> bool {
        if self.config.mode != RecordingMode::Off || !matches!(self.state,RecordingState::Idle)
            || self.background_armed || self.observed.is_some() || self.consent.is_some()
            || self.capture_scope.is_some() || self.active_output.is_some() || self.active_staging.is_some()
            || self.capture_dir.is_some() || self.readback_scope.is_some() || self.start_failure.is_some()
            || self.ring_issue.is_some() || self.pending_manual_start.is_some() || self.pending_manual_close.is_some()
        { return false; }
        #[cfg(target_os="linux")]
        if self.pending_ring.is_some() || self.ring.is_some() || self.sealed_manual.is_some()
            || self.cover_offer.is_some() || self.covered.is_some()
            || self.ring_stopping.as_ref().is_some_and(|stopping|!stopping.is_retired())
            || !self.child.try_lock().is_ok_and(|child|child.is_none())
        { return false; }
        // As for the existing state readout, unmeasured/unavailable support
        // remains an exceptional state rather than a confirmed idle claim.
        let backend_known = self.backend_override.as_ref().map(|caps|caps.recorder.is_some())
            .or_else(|| project_fresh_backend_cache(BACKEND_PROBE.get()?.as_ref(),|value|
                value.as_ref().is_ok_and(|found|found.caps.recorder.is_some())));
        if backend_known != Some(true) { return false; }
        self.async_save.try_lock().is_ok_and(|save|{
            if save.in_flight != 0 || !save.cancel_exits.is_empty() || !save.pending_delivery.is_empty()
                || !save.scoped_pending.is_empty() || !save.save_permits.is_empty() || save.last_error.is_some()
            { return false; }
            #[cfg(any(target_os="linux",test))]
            if !save.replay_reads.is_empty() { return false; }
            true
        })
    }

    /// Eligibility to open a review, not permission to start a capture.
    pub(crate) fn recording_review_ready(&self) -> bool {
        if self.capture_scope.is_some() || self.config.mode == RecordingMode::Off {
            return false;
        }
        #[cfg(target_os="linux")]
        if self.pending_ring.is_some() || self.ring.is_some()
            || self.ring_stopping.as_ref().is_some_and(|stop|!stop.is_retired())
        { return false; }
        if !self.async_save.try_lock().is_ok_and(|state| !state.has_active_save()) { return false; }
        // Passive review eligibility must only consume the cached result.
        let caps = self.backend_override.clone().or_else(|| {
            cached_backend_discovery()?.ok().map(|found| found.caps)
        });
        #[cfg(any(target_os="linux",test))]
        { caps.is_some_and(|caps|matches!(caps.recorder,Some(RecorderBackend::NativeGameCaptureFfmpeg { .. }))) }
        #[cfg(not(any(target_os="linux",test)))]
        { let _=caps; false }
    }

    /// Access the process-wide shared [`RecordingManager`] (poison-safe).
    pub(crate) fn global() -> &'static Mutex<RecordingManager> {
        GLOBAL_MANAGER.get_or_init(|| {
            #[cfg(target_os = "linux")]
            unsafe { libc::atexit(shutdown_recording); }
            Mutex::new(Self::load_or_default())
        })
    }

    /// Load persisted config from `$XDG_CONFIG_HOME/aurora/recording.json` (or
    /// defaults) and warm off-thread backend detection without stalling UI frames.
    fn load_or_default() -> Self {
        warm_backend_probe();
        let config_path = default_config_path();
        let recording_data_root = default_recording_data_root();
        let recordings_dir = recording_data_root.as_deref().map(recordings_below_data_root);
        let config = config_path.as_deref().map(load_config_from).unwrap_or_default();
        let quota_limit=Arc::new(AtomicU64::new(config.max_storage_bytes()));
        // Restore the preference, not permission to capture. Probe status is
        // projected from the refreshable cache rather than latched on startup.
        let state = RecordingState::Idle;
        Self {
            config,
            config_path,
            recordings_dir,
            recording_data_root,
            quota_limit,
            state,
            active_output: None,
            active_staging: None,
            capture_dir: None,
            backend_override: None,
            background_armed: false,
            observed: None,
            consent: None,
            reviewed_retention: None,
            capture_scope: None,
            readback_scope: None,
            start_failure: None,
            ring_issue: None,
            pending_manual_start: None,
            pending_manual_close: None,
            manual_attempt_serial:0,
            usage_probe: Arc::new(Mutex::new(UsageProbe::default())),
            #[cfg(target_os = "linux")]
            pending_ring: None,
            #[cfg(target_os = "linux")]
            ring_stopping: None,
            async_save: Arc::new(Mutex::new(AsyncSaveStatus::default())),
            #[cfg(target_os = "linux")]
            ring: None,
            #[cfg(target_os = "linux")]
            sealed_manual:None,
            #[cfg(target_os="linux")]
            cover_offer:None,
            #[cfg(target_os = "linux")]
            covered:None,
            #[cfg(target_os = "linux")]
            child: Mutex::new(None),
            #[cfg(test)]
            fail_save_worker_spawn: false,
        }
    }

    #[cfg(test)]
    fn new_for_test(
        config_path: PathBuf,
        recordings_dir: PathBuf,
        backend_override: BackendCaps,
    ) -> Self {
        let mut manager = Self::in_memory_for_test(load_config_from(&config_path), backend_override);
        manager.config_path = Some(config_path);
        manager.recording_data_root = recordings_dir.parent().map(Path::to_owned);
        manager.recordings_dir = Some(recordings_dir);
        manager
    }

    #[cfg(test)]
    fn in_memory_for_test(config: RecordingConfig, backend_override: BackendCaps) -> Self {
        let quota_limit=Arc::new(AtomicU64::new(config.max_storage_bytes()));
        let state = if backend_override.recorder.is_none() {
            RecordingState::Unavailable {
                reason: backend_override.unavailable_reason_text(),
            }
        } else {
            RecordingState::Idle
        };
        Self {
            config,
            config_path: None,
            recordings_dir: None,
            recording_data_root: None,
            quota_limit,
            state,
            active_output: None,
            active_staging: None,
            capture_dir: None,
            backend_override: Some(backend_override),
            background_armed: false,
            observed: None,
            consent: None,
            reviewed_retention: None,
            capture_scope: None,
            readback_scope: None,
            start_failure: None,
            ring_issue: None,
            pending_manual_start: None,
            pending_manual_close: None,
            manual_attempt_serial:0,
            usage_probe: Arc::new(Mutex::new(UsageProbe::default())),
            #[cfg(target_os = "linux")]
            pending_ring: None,
            #[cfg(target_os = "linux")]
            ring_stopping: None,
            async_save: Arc::new(Mutex::new(AsyncSaveStatus::default())),
            #[cfg(target_os = "linux")]
            ring: None,
            #[cfg(target_os = "linux")]
            sealed_manual:None,
            #[cfg(target_os="linux")]
            cover_offer:None,
            #[cfg(target_os = "linux")]
            covered:None,
            #[cfg(target_os = "linux")]
            child: Mutex::new(None),
            fail_save_worker_spawn: false,
        }
    }

    fn effective_caps(&self) -> Result<BackendCaps, &'static str> {
        match &self.backend_override {
            Some(caps) => Ok(caps.clone()),
            None => checked_backend_discovery().map(|found| found.caps),
        }
    }

    fn ffmpeg_for_finalization(&self) -> Option<PathBuf> {
        if let Some(caps) = &self.backend_override {
            return caps.ffmpeg.clone();
        }
        warm_backend_probe();
        let state = BACKEND_PROBE.get()?.lock().unwrap_or_else(|e| e.into_inner());
        state.last_ffmpeg.clone()
    }

    /// Trusted running-game observation, not a consent grant. Root must call
    /// this on every actual exclusive-output observation and synchronously
    /// publish None before another window/owner/game is presented.
    pub(crate) fn observe_running_scope(&mut self, scope: Option<RecordingScope>) {
        // Keep passive UI readers current from the trusted runtime observer.
        // This only schedules a bounded worker when refresh or retry is due.
        if self.backend_override.is_none() { warm_backend_probe(); }
        let now = Instant::now();
        let next = scope.filter(RecordingScope::valid);
        #[cfg(target_os="linux")]
        {
            let returning_to_live_cover = self.covered.as_ref().is_some_and(|cover|
                next.as_ref() == Some(&cover.scope) && now < cover.expires);
            let stale_offer = self.cover_offer.as_ref().is_some_and(|offer|
                now >= offer.expires || next.as_ref() != Some(&offer.scope));
            let stale_manual = self.sealed_manual.as_ref().is_some_and(|sealed|
                now >= sealed.expires || next.as_ref() != Some(&sealed.scope));
            if next.is_none()
                || (!returning_to_live_cover
                    && (self.covered.is_some()
                        || self.cover_offer.is_some()
                        || self.sealed_manual.is_some()))
                || stale_offer
                || stale_manual
            {
                self.clear_sealed_replay();
            }
        }
        // Returning to the game retires an unused QAM offer, not a job that
        // was already admitted for this same owner before the return.
        #[cfg(target_os="linux")]
        if next.is_some() && self.cover_offer.as_ref().is_some_and(|o|o.source.is_some()) {
            self.cancel_cover_offer();
        }
        let same = self.observed.as_ref().is_some_and(|(old, seen)| next.as_ref()==Some(old)
            && now.saturating_duration_since(*seen).as_millis() <= CAPTURE_LEASE_MS as u128);
        if same && self.consent.as_ref().is_none_or(|g| g.renew(now)) {
            self.observed = next.map(|s|(s,now));
            return;
        }
        // A covered tail is admitted only via its explicit sealed scope. The
        // previously live save tickets are revoked when that observation dies.
        let returning_to_cover_owner={
            #[cfg(target_os="linux")] { self.covered.as_ref().is_some_and(|cover|
                next.as_ref()==Some(&cover.scope)&&now<cover.expires) }
            #[cfg(not(target_os="linux"))] {false}
        };
        if !returning_to_cover_owner && (self.observed.as_ref().map(|(s, _)| s) != next.as_ref() || !same) {
            self.readback_scope = None;
            self.start_failure = None;
            self.ring_issue = None;
        }
        if !returning_to_cover_owner && (self.observed.is_some()||next.is_some()){self.revoke_save_permits();}
        if let Some(grant) = self.consent.take() { grant.revoke(); }
        let has_live_ring = {
            #[cfg(target_os = "linux")]
            { self.ring.is_some() || self.pending_ring.is_some() }
            #[cfg(not(target_os = "linux"))]
            { false }
        };
        if self.background_armed || has_live_ring { self.stop_background_capture(); }
        if matches!(self.state, RecordingState::Recording { .. }) {
            // Do not silently publish when consent/current scope is lost.
            let _ = self.stop_and_save_with_permission(false);
        }
        self.capture_scope = None;
        self.observed = next.map(|s|(s,now));
    }
    /// Only a trusted same-instance Guide/QAM observer may call this. This
    /// method never renews capture, creates a ticket, or extends a deadline.
    pub(crate) fn observe_covered_scope(&mut self,scope:&RecordingScope){
        #[cfg(target_os="linux")]
        if self.capture_scope.is_none() && self.covered.as_ref().is_some_and(|cover|
            &cover.scope==scope&&Instant::now()<cover.expires){self.observed=None;return;}
        let _=scope;
        self.observe_running_scope(None);
    }
    pub(crate) fn running_scope(&self) -> Option<RecordingScope> {
        self.observed.as_ref().filter(|(_,seen)| seen.elapsed().as_millis() <= CAPTURE_LEASE_MS as u128).map(|(s,_)|s.clone())
    }
    pub(crate) fn active_scope(&self) -> Option<RecordingScope> {
        self.capture_scope.as_ref().filter(|s| self.running_scope().as_ref()==Some(*s)
            && self.consent.as_ref().is_some_and(CaptureGrant::valid) && self.is_recording()).cloned()
    }
    /// Account, login generation and actual compositor target are certified
    /// by ROOT before calling. This projection never waits on a worker lock,
    /// enumerates receipts, or substitutes a different device/game's scope.
    pub(crate) fn scope_capability_readback(&self, expected: &RecordingScope) -> Option<RecordingCapabilityReadback> {
        self.scope_capability_readback_with(expected, capture_exited_reason)
    }

    fn scope_capability_readback_with(
        &self,
        expected: &RecordingScope,
        exited_reason: fn() -> &'static str,
    ) -> Option<RecordingCapabilityReadback> {
        self.scope_capability_readback_observed(expected, exited_reason, &mut false)
    }

    fn scope_capability_readback_observed(
        &self,
        expected: &RecordingScope,
        exited_reason: fn() -> &'static str,
        manual_grant_busy: &mut bool,
    ) -> Option<RecordingCapabilityReadback> {
        *manual_grant_busy=false;
        #[cfg(not(target_os = "linux"))]
        let _ = exited_reason;
        if !expected.valid() { return None; }
        let live = self.observed.as_ref().is_some_and(|(scope, seen)|
            scope == expected && seen.elapsed().as_millis() <= u128::from(CAPTURE_LEASE_MS));
        #[cfg(target_os="linux")]
        let covered = self.covered.as_ref().is_some_and(|cover|
            &cover.scope == expected && Instant::now() < cover.expires);
        #[cfg(not(target_os="linux"))]
        let covered = false;
        if !live && !covered { return None; }
        let initiated = self.readback_scope.as_ref().filter(|(scope, _)| scope == expected);
        let mode = initiated.map_or(self.config.mode, |(_, mode)| *mode);
        #[allow(unused_mut)]
        let mut sealed_replay_ms = (mode == RecordingMode::Background).then_some(0);
        let save = self.async_save.try_lock().ok()?;
        let saving = save.scope_has_pending_save(expected);
        let issue = self.ring_issue.as_ref().filter(|issue| initiated.is_some() && &issue.scope == expected)
            .map(|issue| issue.reason).or_else(|| self.start_failure
                .as_ref().filter(|(scope, _)| scope == expected).map(|&(_, reason)| reason));
        drop(save);
        let phase = if saving {
            RecordingReadbackPhase::Stopping
        } else if let Some(reason) = issue {
            RecordingReadbackPhase::Failed { reason }
        } else {
            #[cfg(target_os="linux")]
            {
                if initiated.is_some() && self.ring_stopping.as_ref().is_some_and(|stopping| !stopping.is_retired()) {
                    RecordingReadbackPhase::Stopping
                } else if covered && self.sealed_manual.as_ref().is_some_and(|s|
                    &s.scope == expected && Instant::now() < s.expires && !s.closed.is_finished()) {
                    RecordingReadbackPhase::Stopping
                } else if !live || self.capture_scope.as_ref() != Some(expected) {
                    RecordingReadbackPhase::Idle
                } else if match self.consent.as_ref().filter(|g| &g.scope == expected)?.manual_seen_status() {
                    ManualKeyReadiness::Ready => false,
                    ManualKeyReadiness::Busy => { *manual_grant_busy=true; true }
                    ManualKeyReadiness::Invalid => true,
                } {
                    return None;
                } else if let Some(ring) = &self.ring {
                    let (phase, ms) = ring.capture_readback(exited_reason)?;
                    if !covered && mode == RecordingMode::Background { sealed_replay_ms = Some(ms); }
                    phase
                } else if let Some(pending) = &self.pending_ring {
                    if Instant::now() >= pending.deadline {
                        RecordingReadbackPhase::Failed { reason: RING_START_TIMEOUT_REASON }
                    } else {
                        let result = pending.result.try_lock().ok()?;
                        match result.as_ref() {
                            Some(Ok(ring)) if !pending.cancelled.load(Ordering::Acquire) => {
                                let (phase, ms) = ring.capture_readback(exited_reason)?;
                                if !covered && mode == RecordingMode::Background { sealed_replay_ms = Some(ms); }
                                phase
                            }
                            Some(Ok(_)) => RecordingReadbackPhase::Stopping,
                            Some(Err(reason)) => RecordingReadbackPhase::Failed { reason: *reason },
                            None if pending.worker_exited() => RecordingReadbackPhase::Failed {
                                reason: if pending.cancelled.load(Ordering::Acquire) {
                                    "Replay start cancelled"
                                } else {
                                    "Replay capture ended unsuccessfully"
                                },
                            },
                            None => RecordingReadbackPhase::Starting,
                        }
                    }
                } else if let RecordingState::Recording { started_unix_secs, .. } = self.state {
                    let mut child = self.child.try_lock().ok()?;
                    match child.as_mut() {
                        Some(c) => {
                            if let Some(reason) = c.manual_terminal_fault() { RecordingReadbackPhase::Failed { reason } }
                            else if !c.running() { RecordingReadbackPhase::Failed { reason: exited_reason() } }
                            else if c.ready() { RecordingReadbackPhase::Healthy { started_unix_secs } }
                            else { RecordingReadbackPhase::Starting }
                        },
                        None => RecordingReadbackPhase::Failed { reason: "Recording source unavailable" },
                    }
                } else {
                    RecordingReadbackPhase::Idle
                }
            }
            #[cfg(not(target_os="linux"))]
            { RecordingReadbackPhase::Idle }
        };
        Some(RecordingCapabilityReadback { phase, sealed_replay_ms })
    }

    pub(crate) fn healthy_scope_readback(&self, expected: &RecordingScope) -> Option<bool> {
        self.scope_capability_readback(expected).map(|readback|
            matches!(readback.phase, RecordingReadbackPhase::Healthy { .. }))
    }

    pub(crate) fn try_state_for_scope(&self, scope: &RecordingScope) -> Option<RecordingState> {
        self.try_state_for_scope_with(scope, capture_exited_reason)
    }

    fn try_state_for_scope_with(
        &self,
        scope: &RecordingScope,
        exited_reason: fn() -> &'static str,
    ) -> Option<RecordingState> {
        Some(match self.scope_capability_readback_with(scope, exited_reason)?.phase {
            RecordingReadbackPhase::Healthy { started_unix_secs } => RecordingState::Recording {
                started_unix_secs, app_id: Some(scope.app_id),
            },
            RecordingReadbackPhase::Starting => RecordingState::Unavailable {
                reason: "Waiting for the approved game stream",
            },
            RecordingReadbackPhase::RebuildingGameAudio => RecordingState::Unavailable {
                reason: "Replay is rebuilding continuous game audio",
            },
            RecordingReadbackPhase::Stopping => RecordingState::Saving,
            RecordingReadbackPhase::Failed { reason } => RecordingState::Unavailable { reason },
            RecordingReadbackPhase::Idle => RecordingState::Idle,
        })
    }

    /// One passive QAM read of the exact current or expressly covered scope.
    /// Missing, stale or contended evidence stays unknown. The readiness
    /// result is display metadata only; explicit actions still revalidate.
    pub(crate) fn try_qam_readback(
        &self,
        expected: &RecordingScope,
    ) -> Option<(RecordingState, Result<(), &'static str>)> {
        self.try_qam_readback_with_probe(expected, BACKEND_PROBE.get().map(Arc::as_ref))
    }

    fn try_qam_readback_with_probe(
        &self,
        expected: &RecordingScope,
        probe: Option<&Mutex<ProbeCell>>,
    ) -> Option<(RecordingState, Result<(), &'static str>)> {
        // The renderer translates after dropping the manager. Even a cold locale
        // initialization must not hold up this passive recording read.
        let state = self.try_state_for_scope_with(expected, || "Recording process exited unexpectedly")?;
        let readiness = match &self.backend_override {
            Some(caps) => caps.game_capture_readiness(BackendCaps::unavailable_reason_key),
            None => project_fresh_backend_cache(probe?, |cached| match cached {
                Ok(found) => found.caps.game_capture_readiness(BackendCaps::unavailable_reason_key),
                Err(reason) => Err(*reason),
            })?,
        };
        Some((state, readiness))
    }

    // The caller has already validated ROOT's authenticated login/target.
    // Repeat backend output freshness at both display and commit; neither API
    // can extend a cover, mint publication authority or select another job.
    fn qam_save_job_scope_current(&self, expected: &RecordingScope) -> bool {
        if !expected.valid() { return false; }
        let now = Instant::now();
        if self.observed.as_ref().is_some_and(|(scope, seen)| scope == expected
            && now.saturating_duration_since(*seen).as_millis() <= u128::from(CAPTURE_LEASE_MS)) {
            return true;
        }
        #[cfg(target_os = "linux")]
        if self.covered.as_ref().is_some_and(|cover| &cover.scope == expected && now < cover.expires) {
            return true;
        }
        false
    }

    pub(crate) fn try_qam_save_job_phase(&self, scope: &RecordingScope, job: u64) -> Option<SaveJobPhase> {
        if !self.qam_save_job_scope_current(scope) { return None; }
        self.try_recording_save_phase(scope, job)
    }

    /// Passive settings read of an already admitted, exact worker after a
    /// view/suspend transition. This is not the live-output cancellation gate.
    pub(crate) fn try_recording_save_phase(&self, scope: &RecordingScope, job: u64) -> Option<SaveJobPhase> {
        let status = self.async_save.try_lock().ok()?;
        if status.cancel_exits.contains_key(&job) && status.completed.get(&job)
            .is_some_and(|receipt| receipt.scope.as_ref() == Some(scope))
        {
            // ROOT has not yet drained this terminal; keep the in-progress
            // presentation even if the worker just exited after queuing it.
            return Some(SaveJobPhase::Cancelling);
        }
        let permit = status.job_permit(scope, job)?;
        let worker = permit.4.as_ref().filter(|job| job.has_worker())?;
        let phase = worker.phase();
        if phase.can_cancel() && (!*permit.0.try_lock().ok()? || !permit.not_expired()) {
            return None;
        }
        (phase != SaveJobPhase::Finished).then_some(phase)
    }

    pub(crate) fn try_cancel_qam_save_job(&self, scope: &RecordingScope, job: u64) -> bool {
        if !self.qam_save_job_scope_current(scope) { return false; }
        self.async_save.try_lock().is_ok_and(|status|
            status.job_permit(scope, job).is_some_and(PublicationPermit::try_cancel_save_job))
    }

    pub(crate) fn state_for_scope(&self, scope: &RecordingScope) -> RecordingState {
        if self.active_scope().as_ref()==Some(scope) { return self.state(); }
        if self.async_save.lock().is_ok_and(|s| s.scope_has_pending_save(scope)) { return RecordingState::Saving; }
        RecordingState::Idle
    }
    pub(crate) fn completed_save_receipts(&self, scope: &RecordingScope) -> Vec<RecordingSaveReceipt> {
        let status = self.async_save.lock().unwrap_or_else(|e|e.into_inner());
        status.completed.values().filter(|r|r.scope.as_ref()==Some(scope)
            && status.delivery_ready(r.job_id)).cloned().collect()
    }
    /// Advisory gallery snapshot. Never wait for the recorder worker on paint.
    #[cfg(target_os = "linux")]
    pub(crate) fn try_completed_save_receipts_for_account(account: u64) -> Option<Vec<RecordingSaveReceipt>> {
        if account == 0 { return None; }
        let manager = GLOBAL_MANAGER.get()?.try_lock().ok()?;
        let status = manager.async_save.try_lock().ok()?;
        Some(status.completed.values().rev()
            .filter(|r| r.scope.as_ref().is_some_and(|s| s.account == account) && r.result.is_ok())
            .take(64).cloned().collect())
    }
    pub(crate) fn save_receipt(&self, scope: &RecordingScope, job_id: u64) -> Option<RecordingSaveReceipt> {
        let status = self.async_save.lock().unwrap_or_else(|e|e.into_inner());
        status.completed.get(&job_id).filter(|r|r.scope.as_ref()==Some(scope)
            && status.delivery_ready(job_id)).cloned()
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn recordings_dir_path(&self) -> Option<PathBuf> {
        self.recordings_dir.clone()
    }
    /// Owner is the currently authenticated account, never the view's profile.
    pub(crate) fn published_asset(&self,owner:u64,job_id:u64)->Option<RecordingAssetReceipt>{
        #[cfg(target_os="linux")]
        {
            let root=self.recordings_dir.as_deref()?;
            let receipt=read_published_asset(root,owner,job_id)?;
            (verified_asset_digest(&receipt.path,receipt.stamp).ok().as_deref()==Some(receipt.sha256.as_str())).then_some(receipt)
        }
        #[cfg(not(target_os="linux"))]
        { let _=(owner,job_id);None }
    }
    fn authorize_scope(&mut self, scope: &RecordingScope) -> Result<CaptureGrant,&'static str> {
        let Some((observed,seen)) = self.observed.as_ref().filter(|(s,t)|s==scope && t.elapsed().as_millis()<=CAPTURE_LEASE_MS as u128) else {
            return Err("Recording requires confirmation of the currently running game and exclusive output");
        };
        if self.capture_scope.is_some() || self.manual_recording() || self.background_armed { return Err("Recording is busy"); }
        // A prior scoped manual finalizer or independently admitted replay
        // owns its one-shot permit and terminal receipt. Starting a new mode
        // here would clear_sealed_replay() and revoke that explicit save.
        // Wait without transferring any old capture/publication authority.
        if self.async_save.lock().map_err(|_| "Recording save status unavailable")?
            .scope_has_pending_save(scope)
        {
            return Err(if matches!(self.state, RecordingState::Saving) {
                "Wait for the manual recording to finish saving"
            } else {
                "Replay save is busy"
            });
        }

        let grant=CaptureGrant::new(observed.clone(),*seen);
        grant.limit_storage_ceiling(self.config.max_storage_bytes());
        self.clear_sealed_replay();
        self.capture_scope=Some(scope.clone()); self.consent=Some(grant.clone()); Ok(grant)
    }
    #[cfg(target_os = "linux")]
    fn authorize_scope_with_audio(&mut self, scope: &RecordingScope, audio: RecordingAudioReceipt) -> Result<CaptureGrant, &'static str> {
        let mut grant = match self.authorize_scope(scope) {
            Ok(grant) => grant,
            Err(reason) => { audio.revoke(); return Err(reason); }
        };
        grant.audio = Some(audio);
        self.consent = Some(grant.clone());
        Ok(grant)
    }

    fn revoke_save_permits(&self){
        let status = self.async_save.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for permit in status.save_permits.values() { permit.revoke(); }
    }
    fn revoke_capture(&mut self) {
        if let Some(g)=self.consent.take(){g.revoke();}
        self.capture_scope=None;
    }

    /// Synchronize `self.state` when a background save worker has finished.
    fn sync_async_state(&mut self) {
        self.poll_ring_start();
        // A panic/early worker exit must not leave an immortal scoped save
        // across a source handoff. Receipts queued by a live worker win. A
        // verified exit with no terminal is unknown, never a saved receipt;
        // any real private/published object and recovery journal are untouched.
        let exited=self.async_save.lock().unwrap_or_else(|e|e.into_inner())
            .unreported_worker_exits();
        for (job,scope) in exited {
            record_scoped_save_receipt(&self.async_save,job,Some(scope.app_id),None,Some(scope),
                Err("Recording save not confirmed"),None,None);
        }
        #[cfg(target_os="linux")]
        if let Some(reason) = self.ring.as_ref().and_then(RingCapture::terminal_failure) {
            let scope = self.current_ring_issue_scope();
            // Revocation/cancellation semantics are unchanged. Keep this
            // exact attempt's original failure, not a later stop error.
            self.stop_background_capture();
            if let Some(scope) = scope {
                self.ring_issue = Some(ScopedRingIssue { scope, reason, announced: false });
            }
        }
        if matches!(self.state, RecordingState::Saving) {
            let done = {
                let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
                !guard.has_active_save()
            };
            if done {
                self.state = RecordingState::Idle;
                #[cfg(target_os = "linux")]
                if self.config.mode == RecordingMode::Background && self.ring.is_none() {
                    self.sync_background_ring();
                }
            }
        }
        // Off may have committed while a ring or finalizer was retiring. A
        // later poll can discard the stale *attempt*, never an undelivered error.
        if self.config.mode == RecordingMode::Off && (self.readback_scope.is_some() || self.start_failure.is_some())
            && self.async_save.try_lock().is_ok_and(|s| s.delivery_settled() && s.last_error.is_none())
        {
            self.retire_quiet_off_readback();
        }
    }

    fn stop_ring_capture(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if let Some(pending) = self.pending_ring.take() {
                pending.cancel();
            }
            if let Some(stopping) = &self.ring_stopping {
                stopping.cancel();
            }
            if let Some(ring) = self.ring.take() { drop(ring); }
        }
    }

    #[cfg(target_os = "linux")]
    fn quarantine_pending_ring(&mut self, pending: PendingRing) {
        pending.cancel();
        if let Some(stopping) = self.ring_stopping.as_mut() {
            if let Some(old) = stopping.pending.replace(pending) {
                old.cancel();
            }
        } else {
            self.ring_stopping = Some(RingStopping::from_pending(pending));
        }
    }

    #[cfg(target_os = "linux")]
    fn retire_ring_nonblocking(&mut self, ring: RingCapture) -> Result<(), &'static str> {
        let stopping = self.ring_stopping.get_or_insert(RingStopping {
            stop_done: None,
            pending: None,
        });
        let res = stopping.attach_ring_stop(ring);
        if stopping.is_retired() {
            self.ring_stopping = None;
        }
        res
    }

    #[cfg(target_os = "linux")]
    fn current_ring_issue_scope(&self) -> Option<RecordingScope> {
        let scope = self.capture_scope.as_ref()?;
        (self.background_armed && self.running_scope().as_ref() == Some(scope)
            && self.readback_scope.as_ref().is_some_and(|(target, mode)|
                target == scope && *mode == RecordingMode::Background)
            && self.consent.as_ref().is_some_and(|grant| &grant.scope == scope && grant.valid()))
            .then(|| scope.clone())
    }

    #[cfg(target_os = "linux")]
    fn poll_ring_start(&mut self) {
        self.poll_ring_start_at(Instant::now());
    }

    #[cfg(target_os = "linux")]
    fn poll_ring_start_at(&mut self, now: Instant) {
        if let Some(stopping) = self.ring_stopping.as_mut() {
            stopping.poll();
            if stopping.is_retired() {
                self.ring_stopping = None;
            }
        }
        let Some(mut pending) = self.pending_ring.take() else { return; };
        let timed_out = now >= pending.deadline;
        let exited = pending.worker_exited();
        let cancelled = pending.cancelled.load(Ordering::Acquire);
        let live_match = self.background_armed
            && self.capture_scope.as_ref() == Some(&pending.scope)
            && self.consent.as_ref().is_some_and(|g| g.scope == pending.scope && g.valid());

        if timed_out || cancelled || !live_match {
            pending.cancel();
            let late = if exited {
                pending.take_result_blocking()
            } else {
                pending.take_result_nonblocking()
            };
            if let Some(Ok(ring)) = late {
                let _ = self.retire_ring_nonblocking(ring);
            }
            let scope = self.current_ring_issue_scope().filter(|s| s == &pending.scope);
            self.background_armed = false;
            self.revoke_capture();
            if !exited {
                self.quarantine_pending_ring(pending);
            } else {
                pending.join_if_exited();
            }
            if timed_out && !cancelled
                && let Some(scope) = scope
            {
                self.ring_issue = Some(ScopedRingIssue {
                    scope,
                    reason: RING_START_TIMEOUT_REASON,
                    announced: false,
                });
            }
            return;
        }

        let ready = pending.take_result_blocking().or_else(|| {
            if pending.worker_exited() {
                // Re-check after observing exit in case the worker wrote
                // its result just before setting finished; an unreported exit
                // settles cleanly instead of wedging pending_ring forever.
                pending.take_result_blocking().or_else(|| {
                    Some(Err(if pending.cancelled.load(Ordering::Acquire) {
                        "Replay start cancelled"
                    } else {
                        "Replay capture ended unsuccessfully"
                    }))
                })
            } else {
                None
            }
        });
        let Some(result) = ready else {
            self.pending_ring = Some(pending);
            return;
        };
        match result {
            Ok(ring) if self.background_armed && self.consent.as_ref().is_some_and(|g|
                g.valid() && g.budget() > 0 && Arc::ptr_eq(&g.ring_limits, &ring.limits)
                && self.capture_scope.as_ref() == Some(&g.scope)) =>
            {
                if pending.worker_exited() { pending.join_if_exited(); }
                self.ring = Some(ring);
            }
            Ok(ring) => {
                // Budget exhaustion can race startup completion. Retain
                // a proven first fault only for the matching live grant.
                let issue = self.current_ring_issue_scope().filter(|_| self.consent.as_ref()
                    .is_some_and(|grant| Arc::ptr_eq(&grant.ring_limits, &ring.limits) && grant.budget() == 0))
                    .map(|scope| ScopedRingIssue {
                        scope,
                        reason: ring.ledger.failure_reason().unwrap_or("Recording storage limit reached"),
                        announced: false,
                    });
                self.background_armed = false;
                self.revoke_capture();
                self.ring_issue = issue;
                let _ = self.retire_ring_nonblocking(ring);
                if pending.worker_exited() { pending.join_if_exited(); }
                else { self.quarantine_pending_ring(pending); }
            }
            Err(reason) => {
                let scope = self.current_ring_issue_scope();
                self.background_armed = false;
                self.revoke_capture();
                if let Some(scope) = scope {
                    self.ring_issue = Some(ScopedRingIssue { scope, reason, announced: false });
                }
                if pending.worker_exited() { pending.join_if_exited(); }
                else { self.quarantine_pending_ring(pending); }
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn poll_ring_start(&mut self) {}

    /// Explicit session capture request. Returns admission, not recording success.
    pub(crate) fn start_background_capture(&mut self) -> Result<(), &'static str> {
        Err("Explicit current game recording confirmation is required")
    }
    pub(crate) fn start_background_capture_scoped(&mut self,scope:&RecordingScope) -> Result<(), &'static str> {
        self.sync_async_state();
        self.start_background_capture_scoped_in_mode(scope,self.config.mode)
    }
    pub(crate) fn start_background_capture_scoped_in_mode(&mut self,scope:&RecordingScope,mode:RecordingMode)->Result<(),&'static str>{
        self.start_background_capture_scoped_with_retention(scope, mode, None, self.config.buffer_minutes)
    }
    pub(crate) fn start_background_capture_scoped_with_retention(&mut self,scope:&RecordingScope,
        mode:RecordingMode, minutes:Option<u16>, approved_ceiling:u16)->Result<(),&'static str>{
        self.sync_async_state();
        if mode!=RecordingMode::Background||self.config.mode==RecordingMode::Off{return Err("Enable background recording in Settings first");}
        let mut grant=self.authorize_scope(scope)?;grant.mode=Some(mode);
        grant.retention_override=minutes;
        grant.limit_segments(live_segment_limit_minutes(approved_ceiling));
        self.consent=Some(grant.clone());
        let result=self.start_background_capture_inner(grant);
        if result.is_err(){self.revoke_capture();}
        result
    }
    #[cfg(target_os="linux")]
    pub(crate) fn start_background_capture_scoped_with_audio(&mut self,scope:&RecordingScope,
        audio:RecordingAudioReceipt)->Result<(),&'static str>{
        self.sync_async_state();
        let grant = self.authorize_scope_with_audio(scope, audio)?;
        let result=self.start_background_capture_inner(grant);
        if result.is_err(){self.revoke_capture();}
        result
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(crate) fn start_background_capture_scoped_with_game_audio(&mut self,scope:&RecordingScope,mode:RecordingMode)->Result<(),&'static str>{
        self.start_background_capture_scoped_with_game_audio_retention(scope, mode, None, self.config.buffer_minutes)
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(crate) fn start_background_capture_scoped_with_game_audio_retention(&mut self,scope:&RecordingScope,
        mode:RecordingMode, minutes:Option<u16>, approved_ceiling:u16)->Result<(),&'static str>{
        self.sync_async_state();
        if mode!=RecordingMode::Background||self.config.mode==RecordingMode::Off{return Err("Enable background recording in Settings first");}
        let mut grant=self.authorize_scope(scope)?;grant.mode=Some(mode);
        if let Err(e)=grant.with_audio_intent(){self.revoke_capture();return Err(e);}
        grant.retention_override=minutes;
        grant.limit_segments(live_segment_limit_minutes(approved_ceiling));
        self.consent=Some(grant.clone());
        let result=self.start_background_capture_inner(grant);
        if result.is_err(){self.revoke_capture();}result
    }
    fn effective_capture_mode(&self)->RecordingMode{
        self.consent.as_ref().map_or(self.config.mode,|g|g.effective_mode(self.config.mode))
    }
    // The pending worker and active ring share this monotonically decreasing
    // grant limit. Never restart, replenish the byte budget or touch another title.
    pub(crate) fn remember_reviewed_retention(&mut self, scope:RecordingScope, minutes:Option<u16>) {
        self.reviewed_retention=Some(ReviewedRetention::new(scope,minutes,self.config.buffer_minutes));
    }
    pub(crate) fn retire_reviewed_retention(&mut self) { self.reviewed_retention=None; }
    pub(crate) fn take_reviewed_retention(&mut self,scope:&RecordingScope)->Option<u16> {
        self.reviewed_retention.take().filter(|review| &review.scope==scope).map(|review| review.ceiling)
    }
    pub(crate) fn restrict_game_retention(&mut self, owner:u64, app_id:u32, minutes:Option<u16>) {
        if let Some(review)=self.reviewed_retention.as_mut() {review.set_title(owner,app_id,minutes,self.config.buffer_minutes);}
        if let Some(grant)=self.consent.as_mut() {
            grant.restrict_title_retention(owner, app_id, self.config.mode, self.config.buffer_minutes, minutes);
        }
    }
    fn start_background_capture_inner(&mut self, grant: CaptureGrant) -> Result<(), &'static str> {
        grant.limit_segments(grant.retention_limit(self.config.buffer_minutes));
        self.poll_ring_start();
        #[cfg(target_os="linux")]
        if self.pending_ring.is_some() || self.ring_stopping.is_some() || self.ring.is_some() {
            return Err(i18n::t!("Recording is busy"));
        }
        let scope = grant.scope.clone();
        self.readback_scope = Some((scope.clone(), RecordingMode::Background));
        self.start_failure = None;
        self.ring_issue = None;
        let result = self.start_background_capture_attempt(grant);
        if let Err(reason) = result { self.start_failure = Some((scope, reason)); }
        result
    }

    fn start_background_capture_attempt(&mut self, grant: CaptureGrant) -> Result<(), &'static str> {
        if grant.effective_mode(self.config.mode) != RecordingMode::Background { return Err(i18n::t!("Enable background recording in Settings first")); }
        if self.manual_recording() { return Err(i18n::t!("Stop the manual recording first")); }
        #[cfg(target_os = "linux")]
        {
            if self.pending_ring.is_some() || self.ring_stopping.is_some() || self.ring.is_some() {
                return Err(i18n::t!("Recording is busy"));
            }
            let caps = self.effective_caps()?;
            if caps.recorder.is_none() { return Err(caps.unavailable_reason_text()); }
            if !matches!(caps.recorder,Some(RecorderBackend::NativeGameCaptureFfmpeg{..})) { return Err("Approved game recording backend is unavailable"); }
            let dir = self.recordings_dir.clone().ok_or("Local recording directory is unavailable")?;
            let cfg = self.config.clone();
            let report = self.async_save.clone();
            let scope = grant.scope.clone();
            let deadline = Instant::now() + RING_START_TIMEOUT;
            let cancelled = Arc::new(AtomicBool::new(false));
            let result = Arc::new(Mutex::new(None));
            let finished = Arc::new(AtomicBool::new(false));
            let worker_finished = finished.clone();
            let worker_cancel = cancelled.clone();
            let worker_result = result.clone();
            let handle = std::thread::Builder::new().name("aurora-rec-ring-start".into()).spawn(move || {
                struct FinishOnDrop(Arc<AtomicBool>);
                impl Drop for FinishOnDrop {
                    fn drop(&mut self) { self.0.store(true, Ordering::Release); }
                }
                let _finish = FinishOnDrop(worker_finished);
                let build = (|| {
                    let check_live = || -> Result<(), &'static str> {
                        if worker_cancel.load(Ordering::Acquire) || !grant.valid() {
                            return Err("Replay start cancelled");
                        }
                        if Instant::now() >= deadline {
                            return Err(RING_START_TIMEOUT_REASON);
                        }
                        Ok(())
                    };
                    check_live()?;
                    let remaining = capture_storage_remaining(&dir, cfg.max_storage_bytes(), || {
                        if worker_cancel.load(Ordering::Acquire) || !grant.valid() {
                            return Err(io::Error::from(io::ErrorKind::Interrupted));
                        }
                        if Instant::now() >= deadline {
                            return Err(io::Error::from(io::ErrorKind::TimedOut));
                        }
                        Ok(())
                    }).map_err(|e| match e.kind() {
                        io::ErrorKind::Interrupted => "Replay start cancelled",
                        io::ErrorKind::TimedOut => RING_START_TIMEOUT_REASON,
                        _ => recording_io_reason(e, "Unable to read recording usage"),
                    })?;
                    if remaining==0 { return Err("Recording storage limit reached"); }
                    grant.set_budget(remaining);
                    if grant.budget()==0{return Err("Recording storage limit reached");}
                    check_live()?;
                    let ring_dir = dir.join(RING_SUBDIR_NAME);
                    ensure_safe_directory(&dir).and_then(|_| ensure_safe_directory(&ring_dir))
                        .map_err(|e| recording_io_reason(e, "Unable to access the replay buffer directory"))?;
                    let directory = Arc::new(tempfile::Builder::new().prefix("session-").tempdir_in(&ring_dir)
                        .map_err(|e| recording_io_reason(e, "Unable to access the replay buffer directory"))?);
                    check_live()?;
                    let recorder = caps.recorder.as_ref().ok_or(caps.unavailable_reason_text())?;
                    let max_segments = grant.retention_limit(cfg.buffer_minutes);
                    let prefix = next_ring_segment_prefix(grant.scope.session);
                    let ledger=Arc::new(ReplayLedger::new(directory.path().to_owned(),prefix));
                    grant.bind_replay_source(&ledger)?;
                    let captures = spawn_linux_ring_recorder(recorder, cfg.video(), ledger.clone(),grant.clone())?;
                    let [capture] = captures.as_slice() else { return Err("Approved game recording backend is unavailable"); };
                    let expected_audio = capture.audio_expected();
                    let children = Arc::new(Mutex::new(captures));
                    let stop_flag = Arc::new(AtomicBool::new(false));
                    grant.limit_segments(max_segments);
                    let limits=grant.ring_limits.clone();
                    let mut ring = RingCapture { directory: directory.clone(), started_unix_secs: now_unix_secs(),
                        worker: None, stop_flag: stop_flag.clone(), video: cfg.video(), expected_audio,
                        limits: limits.clone(), children: children.clone(),ledger:ledger.clone() };
                    check_live()?;
                    ring.worker = Some(spawn_ring_pruner(stop_flag,directory,limits,children,report,ledger)
                        .map_err(|_| "Unable to start replay buffer quota cleanup")?);
                    check_live()?;
                    Ok(ring)
                })();
                let _ = publish_pending_ring_result(
                    &worker_cancel,
                    &grant,
                    deadline,
                    Instant::now(),
                    &worker_result,
                    build,
                );
            }).map_err(|_| "Unable to start replay capture worker")?;
            self.pending_ring = Some(PendingRing {
                scope,
                deadline,
                cancelled,
                finished,
                result,
                worker: Some(handle),
            });
            self.background_armed = true;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        { Err(unavailable_reason()) }
    }

    /// Explicit stop or a hard boundary also cancels pending publication.
    pub(crate) fn stop_background_capture(&mut self) {
        self.ring_issue = None;
        if self.readback_scope.as_ref().is_some_and(|(_, mode)| *mode == RecordingMode::Background) {
            self.start_failure = None;
        }
        #[cfg(target_os="linux")]
        {
            let carried = self.covered.as_ref().filter(|cover| cover.background_replay)
                .map(|cover| cover.scope.clone());
            self.cancel_cover_offer();
            if let Some(scope) = carried {
                // background_armed is already false after the ordinary cover
                // path. An explicit Stop is a hard boundary, not a second
                // covered edge; cancel any still-unclaimed same-scope replay.
                self.async_save.lock().unwrap_or_else(|e| e.into_inner())
                    .revoke_replays_for_scope(&scope);
                self.covered = None;
            }
        }
        if self.background_armed { self.revoke_save_permits(); }
        self.stop_background_capture_source();
    }

    /// Stop the only capture authority. The ordinary-cover caller has
    /// separately resolved each old publication permit before retiring it.
    fn stop_background_capture_source(&mut self) {
        #[cfg(target_os="linux")]
        let stopped_scope = self.capture_scope.clone();
        if self.background_armed { self.revoke_capture(); }
        self.background_armed = false;
        #[cfg(target_os = "linux")]
        {
            if self.ring.is_some() || self.pending_ring.is_some(){self.revoke_capture();}
            let pending = self.pending_ring.take();
            if let Some(p) = &pending { p.cancel(); }
            let ring = self.ring.take();
            if let Some(r) = &ring { r.stop_flag.store(true, Ordering::Release); }
            if let Some(mut pending) = pending {
                if let Some(Ok(late_ring)) = pending.take_result_nonblocking() {
                    let _ = self.retire_ring_nonblocking(late_ring);
                }
                if pending.worker_exited() {
                    if let Some(Ok(late_ring)) = pending.take_result_blocking() {
                        let _ = self.retire_ring_nonblocking(late_ring);
                    }
                    pending.join_if_exited();
                } else {
                    self.quarantine_pending_ring(pending);
                }
            }
            if let Some(ring) = ring {
                if let Err(reason) = self.retire_ring_nonblocking(ring) {
                    if let Some(scope) = stopped_scope.filter(|scope| self.running_scope().as_ref() == Some(scope)) {
                        self.ring_issue.get_or_insert(ScopedRingIssue { scope, reason, announced: false });
                    }
                }
            }
            if let Some(stopping) = self.ring_stopping.as_mut() {
                stopping.poll();
                if stopping.is_retired() {
                    self.ring_stopping = None;
                }
            }
        }
    }

    fn sync_background_ring(&mut self) {
        // Settings paint and asynchronous clip completion never grant permission.
        // An explicitly armed session may update live bounds, not silently restart.
        self.poll_ring_start();
        if self.effective_capture_mode() != RecordingMode::Background || self.manual_recording() {
            self.stop_background_capture();
            return;
        }
        #[cfg(target_os = "linux")]
        if let Some(ring) = &self.ring {
            let mut limit=ring.limits.lock().unwrap_or_else(|e|e.into_inner());
            limit.0=limit.0.min(self.consent.as_ref().map_or(0, |g|g.retention_limit(self.config.buffer_minutes)));
            limit.1=limit.1.min(self.consent.as_ref().map_or(0,CaptureGrant::budget));
        }
    }

    pub(crate) fn background_capture_requested(&self) -> bool { self.background_armed }

    pub(crate) fn recording_backend_ready(&self) -> Result<(), &'static str> {
        self.effective_caps()?.game_capture_readiness(BackendCaps::unavailable_reason_text)
    }

    pub(crate) fn recording_usage_snapshot(&self) -> Option<Result<RecordingUsage, &'static str>> {
        self.usage_observation_snapshot().map(|value| value.and_then(RecordingUsageObservation::settings))
    }

    fn budget_usage_snapshot(&self) -> Option<Result<RecordingUsage, &'static str>> {
        self.usage_observation_snapshot().map(|value| value.map(|reading| reading.inventory))
    }

    fn usage_observation_snapshot(&self) -> Option<Result<RecordingUsageObservation, &'static str>> {
        let Some(root) = self.recordings_dir.as_ref() else {
            return Some(Err("Local recording directory is unavailable"));
        };
        let mut probe = self.usage_probe.lock().unwrap_or_else(|e| e.into_inner());
        let started = Instant::now();
        if let Some(slot) = probe.begin(started) {
            let root = root.clone();
            let data_root = self.recording_data_root.clone();
            let shared = self.usage_probe.clone();
            if std::thread::Builder::new().name("aurora-rec-usage".into()).spawn(move || {
                let value = measure_usage_probe(|| observe_recording_usage(&root, data_root.as_deref(), || {
                    // Cooperate between directory entries; an OS read that
                    // does not return still consumes its bounded worker slot.
                    if usage_within(Instant::now(), started, USAGE_PROBE_TIMEOUT) {
                        Ok(())
                    } else {
                        Err(io::Error::from(io::ErrorKind::TimedOut))
                    }
                }));
                shared.lock().unwrap_or_else(|e| e.into_inner()).finish(slot, Instant::now(), value);
            }).is_err() {
                probe.finish(slot, Instant::now(), Err(USAGE_PROBE_UNAVAILABLE));
            }
        }
        probe.snapshot(Instant::now())
    }

    /// A settings screen has no authority to project an unrelated global
    /// worker or its error. Keep the read passive and scoped to current capture.
    pub(crate) fn scoped_settings_status(&self, scope: Option<&RecordingScope>) -> &'static str {
        let state = scope.and_then(|scope| self.try_state_for_scope(scope));
        match state {
            Some(RecordingState::Recording { .. }) => i18n::t!("Recording"),
            Some(RecordingState::Unavailable { reason }) => capture_unavailable_label(reason),
            Some(RecordingState::Idle | RecordingState::Saving) => i18n::t!("No active recording"),
            None => i18n::t!("No authorized game recording session"),
        }
    }

    /// Non-destructive inspection: do not consume the media gallery's save receipt.
    #[cfg(test)]
    pub(crate) fn display_status(&mut self) -> String {
        self.sync_async_state();
        let state = self.state();
        let info = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        let lang = i18n::language();
        let mut lines = vec![recording_state_label(&state, lang).to_owned()];
        if let Some(err) = info.last_error {
            lines.push(capture_reason_for_language(err, CaptureStatusKind::SaveFailure, lang).to_owned());
        }
        if self.config.mode == RecordingMode::Background {
            if !self.background_armed { lines.push(i18n::t!("Background recording is not active in this session").to_string()); }
            #[cfg(target_os = "linux")]
            if self.pending_ring.is_some() { lines.push(i18n::t!("Starting replay buffer").to_string()); }
            #[cfg(target_os = "linux")]
            if let Some(ring) = &self.ring {
                let next = self.config.video();
                if (ring.video.quality, ring.video.max_height) != (next.quality, next.max_height) {
                    lines.push(i18n::t!("Restart background recording to apply recording quality").to_string());
                }
            }
            if let Some(issue) = self.ring_issue.as_ref().filter(|issue| self.running_scope().as_ref() == Some(&issue.scope)) {
                lines.push(capture_reason_for_language(issue.reason, CaptureStatusKind::ReplayFailure, lang).to_owned());
            }
            #[cfg(target_os = "linux")]
            if let Some(ring) = self.ring.as_mut() {
                if !ring.healthy() {
                    lines.push(i18n::t!("Replay capture stopped unexpectedly").to_string());
                } else {
                    lines.push(i18n::t!("Replay buffer active").to_string());
                }
            }
            if info.ring_pruned > 0 {
                lines.push(format!("{}: {}", i18n::t!("Replay segments cleaned"), info.ring_pruned));
            }
        }
        lines.join(" · ")
    }

    /// Capability inventory is advisory; the actual approved capture still
    /// proves encoder/decoder identity on its own first frame geometry.
    pub(crate) fn hardware_encoding_available(&self) -> Option<bool> {
        match &self.backend_override {
            Some(caps) => Some(caps.advertises_native_recording_hardware()),
            None => cached_backend_discovery()
                .map(|result| result.is_ok_and(|found| found.caps.advertises_native_recording_hardware())),
        }
    }

    pub(crate) fn recording_encoder_readback(&self, viewer: u64) -> Option<RecordingEncoderReadback> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let scope = self.running_scope().filter(|scope| scope.account == viewer && viewer != 0)?;
            let grant = self.consent.as_ref().filter(|g| g.scope == scope)?;
            if self.capture_scope.as_ref() != Some(&scope)
                || !grant.seen.try_lock().ok()?.is_some_and(|t| t.elapsed().as_millis() <= u128::from(CAPTURE_LEASE_MS))
            { return None; }
            if let Some(ring) = &self.ring {
                let children = ring.children.try_lock().ok()?;
                let [Capture::Native(capture)] = children.as_slice() else { return None; };
                capture.encoder_readback()
            } else {
                let child = self.child.try_lock().ok()?;
                let Some(Capture::Native(capture)) = child.as_ref() else { return None; };
                capture.encoder_readback()
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = viewer; None }
    }

    /// This changes only the disk preference for the next admitted capture.
    /// Never invoke the mode/quota/worker lifecycle on a preference-only edit.
    pub(crate) fn update_hardware_encoding(&mut self, enabled: bool) -> io::Result<()> {
        if self.config.allow_hardware_encoding == enabled { return Ok(()); }
        let path = self.config_path.as_ref().ok_or_else(|| io::Error::other("Recording configuration path unavailable"))?;
        let next = RecordingConfig { allow_hardware_encoding: enabled, ..self.config.clone() };
        save_config_to(path, &next)?;
        let persisted: RecordingConfig = serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)?;
        if persisted.clamped() != next { return Err(io::Error::other("Recording configuration readback did not match")); }
        self.config = next;
        Ok(())
    }

    /// Run one bounded cold metadata review without holding the manager.
    /// No auth or capture context is recreated by this read.
    #[cfg(target_os = "linux")]
    pub(crate) fn begin_cold_recovery_preview(&self, owner: u64, current: Arc<AtomicBool>,
        continuation: Option<&RecordingRecoveryRead>) -> io::Result<RecordingRecoveryRead> {
        static BUSY: AtomicBool = AtomicBool::new(false);
        let Some(root) = self.recordings_dir.clone() else {
            return Err(io::ErrorKind::NotFound.into());
        };
        if owner == 0 || !current.load(Ordering::Acquire)
            || continuation.is_some_and(|read| read.owner != owner || read.root != root
                || !Arc::ptr_eq(&read.visit, &current)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let output = Arc::new(Mutex::new(None));
        let cursor = continuation.map(|read|read.cursor.clone()).unwrap_or_default();
        let writer = output.clone();
        let worker_cursor = cursor.clone();
        let worker_root = root.clone();
        let worker_visit = current.clone();
        let seen = continuation.map(|read|read.seen.clone()).unwrap_or_else(||Arc::new(Mutex::new(Instant::now())));
        let worker_seen = seen.clone();
        let guard_checked=continuation.map(|read|read.guard_checked.clone()).unwrap_or_else(||Arc::new(Mutex::new(Instant::now())));
        let guard_busy=continuation.map(|read|read.guard_busy.clone()).unwrap_or_default();
        if let Err(error) = std::thread::Builder::new().name("aurora-rec-cold-preview".into()).spawn(move || {
            struct Release;
            impl Drop for Release {
                fn drop(&mut self) { BUSY.store(false, Ordering::Release); }
            }
            let _slot = Release;
            let now = Instant::now();
            let preview = worker_cursor.lock().map_err(|_|io::ErrorKind::Interrupted.into())
                .and_then(|mut cursor|recovery::preview_step(&worker_root, owner, &mut cursor,
                    || {
                        let fresh=worker_visit.load(Ordering::Acquire)
                            && worker_seen.lock().is_ok_and(|seen|seen.elapsed()<Duration::from_millis(750));
                        if !fresh { worker_visit.store(false,Ordering::Release); }
                        fresh
                    }, || now.elapsed() < Duration::from_secs(2)));
            if let Ok(mut result) = writer.lock() {
                *result = Some(if worker_visit.load(Ordering::Acquire) { preview }
                    else { Err(io::ErrorKind::Interrupted.into()) });
            }
        }) {
            BUSY.store(false, Ordering::Release);
            return Err(error);
        }
        Ok(RecordingRecoveryRead { progress:output, cursor, owner, root, visit:current, seen, guard_checked, guard_busy })
    }

    /// Return the active recording configuration.
    fn publication_quota(&self,root:&Path,admitted:u64,clip:u64)->PublicationQuota{
        PublicationQuota::new(root.to_owned(),self.quota_limit.clone(),admitted.min(self.config.max_storage_bytes()),clip)
    }

    /// Nonblocking trim admission snapshot. A cold manager is resolved by the
    /// export worker before reading the source; a contended manager is busy.
    pub(crate) fn try_trim_quota(root:&Path)->Result<Option<PublicationQuota>,&'static str>{
        let Some(global)=Self::try_global() else{return Ok(None);};
        let manager=global.try_lock().map_err(|_|"Recording is busy")?;
        if manager.recordings_dir.as_deref()!=Some(root){return Err("Recording directory changed");}
        Ok(Some(manager.publication_quota(root,manager.config.max_storage_bytes(),u64::MAX)))
    }

    pub(crate) fn resolve_trim_quota(root:&Path,admission:Option<PublicationQuota>)->Result<PublicationQuota,&'static str>{
        if let Some(quota)=admission{return Ok(quota);}
        // A cold gallery has no live config snapshot. Initialize on the
        // blocking worker, then capture the configured original ceiling.
        let manager=Self::global().lock().map_err(|_|"Recording quota unavailable")?;
        if manager.recordings_dir.as_deref()!=Some(root){return Err("Recording directory changed");}
        Ok(manager.publication_quota(root,manager.config.max_storage_bytes(),u64::MAX))
    }

    pub(crate) fn config(&self) -> &RecordingConfig {
        &self.config
    }

    /// A non-Off preference change must not implicitly discard an unresolved
    /// manual tail or revoke an already admitted save in the current scope.
    /// Only ROOT's observed running/covered scope is evidence; the optional
    /// launch is the per-game caller's additional current-session constraint.
    /// This is read-only: no ticket, permit, capture, or config is changed.
    pub(crate) fn preflight_non_off_mode_change(
        &self,
        old: RecordingMode,
        next: RecordingMode,
        launch: Option<(u64, u32, u64)>,
    ) -> Result<(), &'static str> {
        if old == RecordingMode::Off || next == RecordingMode::Off { return Ok(()); }
        let current_scope = self.running_scope();
        #[cfg(target_os="linux")]
        let current_scope = current_scope.or_else(|| {
            if self.observed.is_some() { return None; }
            self.covered.as_ref().filter(|cover| Instant::now() < cover.expires)
                .map(|cover| cover.scope.clone())
        });
        let Some(scope) = current_scope.filter(|scope| launch.is_none_or(|launch|
            launch == (scope.account, scope.app_id, scope.session))) else { return Ok(()); };
        if self.sealed_manual_ticket(&scope).is_some() {
            return Err("Manual recording stopped. Save or discard this recording.");
        }
        let status = self.async_save.lock().map_err(|_| "Recording save status unavailable")?;
        if status.scope_has_pending_save(&scope) {
            return Err(if matches!(self.state, RecordingState::Saving) {
                "Wait for the manual recording to finish saving"
            } else { "Replay save is busy" });
        }
        Ok(())
    }

    /// Update and atomically persist the recording configuration (values clamped),
    /// keeping confirmed preference commit distinct from scoped teardown outcome.
    pub(crate) fn update_config_detailed(
        &mut self,
        cfg: RecordingConfig,
    ) -> Result<RecordingConfigCommit, RecordingConfigUpdateError> {
        let clamped = cfg.clamped();
        let old_mode = self.config.mode;
        // A non-Off mode switch is not cancellation of an already admitted
        // same-live-session save. Keep the old preference and source until
        // its terminal receipt; do not carry its permission into a new mode.
        // Off, a lower storage ceiling, and lost/foreign scope retain the
        // existing hard revocation behavior.
        if old_mode != clamped.mode
            && clamped.max_storage_bytes() >= self.config.max_storage_bytes()
        {
            self.preflight_non_off_mode_change(old_mode, clamped.mode, None)
                .map_err(|reason| {
                    let kind = if reason == "Recording save status unavailable" {
                        io::ErrorKind::Other
                    } else { io::ErrorKind::WouldBlock };
                    RecordingConfigUpdateError::Preflight { kind, reason }
                })?;
        }
        // Persistence failure must not change preference or capture lifecycle.
        let path = self.config_path.as_ref().ok_or_else(|| {
            RecordingConfigUpdateError::Persist(io::Error::other("Recording configuration path unavailable"))
        })?;
        save_config_to(path, &clamped).map_err(RecordingConfigUpdateError::Persist)?;
        // The worker checks this shared current preference immediately before
        // the one-shot publication. The UI never takes a root publication lock.
        self.quota_limit.store(clamped.max_storage_bytes(),Ordering::Release);
        // A disk preference does not grant a new capture session. Selecting
        // Background arms only this current process; the dedicated explicit
        // start action is available after a cold launch.
        if clamped.mode != old_mode {
            // Now the preference has committed and any same-scope non-Off
            // ownership conflict was already rejected. An expired/foreign
            // tail (or explicit Off) must not survive this revocation.
            self.clear_sealed_replay();
            #[cfg(not(target_os="linux"))]
            self.revoke_save_permits();
            if self.background_armed {self.stop_background_capture();}
        }
        if clamped.mode != RecordingMode::Background && self.effective_capture_mode()!=RecordingMode::Background {
            self.background_armed = false;
        } else if old_mode != RecordingMode::Background {
            // The preference is saved; capture requires the separate explicit action.
            self.background_armed = false;
        }
        // Disk preferences may loosen the next explicit grant, never this
        // one. Pending startup, pruner and encoder share these same atomics.
        #[cfg(target_os="linux")]
        {
            if clamped.max_storage_bytes()<self.config.max_storage_bytes(){
                self.clear_sealed_replay();
                if let Some(g)=&self.consent {
                    // A slow inventory never runs under the UI manager lock.
                    // Unknown usage is conservatively no new capture budget;
                    // actual saved bytes are checked by the publisher.
                    let left=self.budget_usage_snapshot().and_then(Result::ok)
                        .map_or(0,|usage|clamped.max_storage_bytes().saturating_sub(usage.saved_bytes));
                    g.limit_storage_ceiling(clamped.max_storage_bytes());
                    g.set_budget(left);
                }
            }
            if let Some(g)=&self.consent{g.limit_segments(g.retention_limit(clamped.buffer_minutes));}
        }
        if let Some(review)=self.reviewed_retention.as_mut() {review.tighten(clamped.buffer_minutes);}
        self.config = clamped;
        let mut teardown = RecordingTeardownOutcome::Clean;
        if self.config.mode == RecordingMode::Off {
            let active_scope = self.capture_scope.clone();
            self.clear_sealed_replay();
            #[cfg(not(target_os="linux"))]
            self.revoke_save_permits();
            self.stop_background_capture();
            #[cfg(target_os = "linux")]
            if let Some(issue) = self.ring_issue.as_ref()
                && issue.reason == "Unable to start replay stop worker"
            {
                teardown = RecordingTeardownOutcome::Failed {
                    scope: Some(issue.scope.clone()),
                    job_id: None,
                    reason: issue.reason,
                    recovery_path: None,
                };
            } else if self.ring_stopping.as_ref().is_some_and(|s| !s.is_retired()) {
                teardown = RecordingTeardownOutcome::Stopping {
                    scope: active_scope.clone(),
                    job_id: None,
                };
            }
            if matches!(self.state, RecordingState::Recording { .. }) {
                match self.stop_and_save_detailed(false, None) {
                    ManualStopOutcome::Idle => {}
                    ManualStopOutcome::Launched { job_id, scope, .. } => {
                        teardown = RecordingTeardownOutcome::Stopping {
                            scope,
                            job_id: Some(job_id),
                        };
                    }
                    ManualStopOutcome::SpawnFailed { job_id, scope, reason, recovery_path } => {
                        teardown = RecordingTeardownOutcome::Failed {
                            scope,
                            job_id: Some(job_id),
                            reason,
                            recovery_path,
                        };
                    }
                }
            } else if matches!(teardown, RecordingTeardownOutcome::Clean) && self.is_saving() {
                self.sync_async_state();
                if self.is_saving() {
                    teardown = RecordingTeardownOutcome::Stopping {
                        scope: active_scope,
                        job_id: None,
                    };
                }
            }
        } else {
            self.sync_async_state();
        }
        // Changing duration/quality while a live ring exists updates its limits,
        // but never implicitly starts a new display capture.
        #[cfg(target_os = "linux")]
        if let Some(ring) = &self.ring {
            let mut limit=ring.limits.lock().unwrap_or_else(|e|e.into_inner());
            limit.0=limit.0.min(self.consent.as_ref().map_or(0, |g|g.retention_limit(self.config.buffer_minutes)));
            limit.1=limit.1.min(self.consent.as_ref().map_or(0,CaptureGrant::budget));
        }
        if self.effective_capture_mode() != RecordingMode::Background {
            // A per-game background grant may have been fenced while the
            // global preference stayed Manual. An unrelated settings save is
            // not an explicit Stop, nor a reason to cancel its accepted clip.
            if self.background_armed { self.stop_background_capture(); }
            else { self.stop_background_capture_source(); }
        }
        if old_mode != RecordingMode::Off && self.config.mode == RecordingMode::Off
            && matches!(teardown, RecordingTeardownOutcome::Clean)
        {
            let settled = self.async_save.lock().unwrap_or_else(|e| e.into_inner()).clear_settled_error(SaveNoticeAck::OffTransition);
            if settled { self.retire_quiet_off_readback(); }
        }
        Ok(RecordingConfigCommit {
            mode: self.config.mode,
            teardown,
        })
    }

    /// Update and atomically persist the recording configuration (values clamped),
    /// starting or stopping background segmented ring-buffer capture cleanly.
    pub(crate) fn update_config(&mut self, cfg: RecordingConfig) -> io::Result<()> {
        match self.update_config_detailed(cfg) {
            Ok(RecordingConfigCommit {
                mode: RecordingMode::Off,
                teardown: RecordingTeardownOutcome::Failed { reason, .. },
            }) => Err(io::Error::other(format!(
                "{} · {}",
                i18n::t!("Recording off"),
                capture_save_failure_label(reason),
            ))),
            Ok(RecordingConfigCommit {
                teardown: RecordingTeardownOutcome::Failed { reason, .. },
                ..
            }) => Err(io::Error::other(capture_save_failure_label(reason))),
            Ok(_) => Ok(()),
            Err(err) => Err(err.into_io()),
        }
    }

    /// Return the current recording lifecycle state (reflecting completed
    /// background save transitions, finished backend probes, and early recorder
    /// process exit without blocking).
    pub(crate) fn state(&self) -> RecordingState {
        if self.capture_scope.is_some() && !self.consent.as_ref().is_some_and(CaptureGrant::valid){return RecordingState::Unavailable{reason:"Recording authorization expired"};}
        #[cfg(target_os = "linux")]
        if let Some(pending) = &self.pending_ring {
            if Instant::now() < pending.deadline
                && !pending.cancelled.load(Ordering::Acquire)
                && let Ok(guard) = pending.result.try_lock()
                && let Some(Ok(ring)) = guard.as_ref() && ring.healthy() {
                return RecordingState::Recording { started_unix_secs: ring.started_unix_secs, app_id: self.capture_scope.as_ref().map(|s|s.app_id) };
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(ring) = &self.ring {
            return if ring.healthy() {
                RecordingState::Recording { started_unix_secs: ring.started_unix_secs, app_id: self.capture_scope.as_ref().map(|s|s.app_id) }
            } else { RecordingState::Unavailable { reason: ring.ledger.failure_reason().unwrap_or_else(capture_exited_reason) } };
        }
        match &self.state {
            RecordingState::Saving => {
                let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.has_active_save() {
                    return RecordingState::Idle;
                }
            }
            RecordingState::Idle => {
                if self.backend_override.is_none() {
                    let reason = match cached_backend_discovery() {
                        Some(Ok(found)) if found.caps.recorder.is_none() => {
                            Some(found.caps.unavailable_reason_text())
                        }
                        Some(Err(reason)) => Some(reason),
                        None => Some(i18n::t!("Checking recording support")),
                        _ => None,
                    };
                    if let Some(reason) = reason {
                        return RecordingState::Unavailable { reason };
                    }
                }
            }
            RecordingState::Recording { .. } => {
                #[cfg(target_os = "linux")]
                {
                    let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(child) = child_guard.as_mut() {
                        if let Some(reason) = child.manual_terminal_fault() {
                            return RecordingState::Unavailable { reason };
                        }
                        if !child.running() {
                            return RecordingState::Unavailable { reason: capture_exited_reason() };
                        }
                    }
                    if child_guard.as_ref().is_some_and(|child| !child.ready()) {
                        return RecordingState::Unavailable { reason: "Waiting for the approved game stream" };
                    }
                }
            }
            RecordingState::Unavailable { .. } => {}
        }
        self.state.clone()
    }

    /// ROOT supplies the exact currently authorized, observed launch before
    /// asking for active_scope(). A failed source is never itself proof of
    /// current authorization. Delayed notices cannot migrate across scopes.
    pub(crate) fn reconcile_current_capture_exit(&mut self, expected: Option<&RecordingScope>) -> Option<&'static str> {
        self.sync_async_state();
        let live = self.running_scope();
        let current = expected.filter(|scope| live.as_ref() == Some(*scope));
        if current.is_some() && self.capture_scope.as_ref() == current
            && let Some(reason) = self.reconcile_early_exit()
        {
            return Some(reason);
        }
        self.ring_issue.as_mut().and_then(|issue| issue.take_notice(current))
    }

    /// Reconcile an unexpectedly exited recorder child process back to retryable
    /// [`RecordingState::Idle`], clearing stale handles and staging paths without
    /// blocking or touching `async_save`.
    ///
    /// Genuine missing-backend states (`RecordingState::Unavailable` or `Idle`
    /// with no recorder capability) are left strictly untouched.
    pub(crate) fn reconcile_early_exit(&mut self) -> Option<&'static str> {
        #[cfg(target_os = "linux")]
        {
            if !matches!(self.state, RecordingState::Recording { .. }) {
                return None;
            }
            let (exited, fault) = {
                let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
                let child = child_guard.as_mut()?;
                let fault = child.manual_terminal_fault();
                // Keep the stopped capture until the original denied finalizer
                // consumes the join. A peek is not a new publication right.
                (fault.is_some() || !child.running(), fault)
            };
            if !exited {
                return None;
            }
            if self.capture_scope.is_some(){
                // A spontaneous exit is not explicit permission to publish.
                let _=self.stop_and_save_with_permission(false);
            } else {
                *self.child.lock().unwrap_or_else(|e|e.into_inner())=None;
                self.active_output=None;self.active_staging=None;
                let _=preserve_capture_dir(self.capture_dir.take());
                self.state=RecordingState::Idle;
            }
            let reason = fault.unwrap_or_else(capture_exited_reason);
            self.async_save.lock().unwrap_or_else(|e| e.into_inner()).note_error(reason, None);
            Some(reason)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = self;
            None
        }
    }

    /// Existing global chrome, overlay and quick-access badges represent either capture mode.
    fn manual_recording(&self) -> bool {
        matches!(self.state, RecordingState::Recording { .. }) && self.is_recording()
    }

    pub(crate) fn is_recording(&self) -> bool {
        matches!(self.state(), RecordingState::Recording { .. })
    }

    /// Returns `true` while a background clip finalize/remux job is running.
    pub(crate) fn is_saving(&self) -> bool {
        let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        guard.has_active_save()
    }

    /// Drain oldest *completed* job, retaining every completion independently of
    /// arrival order. Legacy consumers and scoped consumers drain the same FIFO.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn take_completed_save(&mut self) -> Option<Result<PathBuf, &'static str>> {
        self.take_completed_save_receipt().map(|r| r.result)
    }

    pub(crate) fn take_completed_save_receipt(&mut self) -> Option<RecordingSaveReceipt> {
        self.sync_async_state();
        let (receipt, retired_cancel, settled) = self.async_save.lock()
            .unwrap_or_else(|e| e.into_inner()).take_ready_receipt()?;
        if retired_cancel { self.sync_async_state(); }
        if settled { self.retire_quiet_off_readback(); }
        Some(receipt)
    }

    fn retire_quiet_off_readback(&mut self) {
        if self.config.mode != RecordingMode::Off || self.capture_scope.is_some() || self.consent.is_some()
            || self.background_armed || self.ring_issue.is_some()
            || matches!(self.state, RecordingState::Recording { .. } | RecordingState::Saving) { return; }
        #[cfg(target_os = "linux")]
        if self.pending_ring.is_some() || self.ring.is_some() || self.sealed_manual.is_some()
            || self.ring_stopping.as_ref().is_some_and(|stop| !stop.is_retired()) { return; }
        self.start_failure = None;
        self.readback_scope = None;
    }

    #[cfg(test)]
    pub(crate) fn last_completed_clip(&self) -> Option<PathBuf> {
        let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_completed_clip.clone()
    }

    #[cfg(test)]
    pub(crate) fn last_error(&self) -> Option<&'static str> {
        let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_error
    }

    #[cfg(test)]
    fn wait_for_save_for_test(&mut self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if !self.is_saving() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.sync_async_state();
    }

    /// Elapsed seconds for the current recording session (`0` when not recording).
    pub(crate) fn elapsed_secs(&self, now_unix_secs: u64) -> u64 {
        match self.state() {
            RecordingState::Recording {
                started_unix_secs, ..
            } => now_unix_secs.saturating_sub(started_unix_secs),
            _ => 0,
        }
    }

    /// Start manual game recording to `$XDG_DATA_HOME/aurora/recordings/`.
    pub(crate) fn start_manual(
        &mut self,
        app_id: Option<u32>,
        now_unix_secs: u64,
    ) -> Result<(), &'static str> {
        let _ = (app_id, now_unix_secs);
        let caps = self.effective_caps()?;
        if caps.recorder.is_none(){return Err(caps.unavailable_reason_text());}
        if self.config.mode==RecordingMode::Off{return Err(i18n::t!("Enable recording in Settings first"));}
        Err("Explicit current game recording confirmation is required")
    }
    pub(crate) fn start_manual_scoped(&mut self,scope:&RecordingScope,now_unix_secs:u64)->Result<(),&'static str> {
        self.sync_async_state();
        self.start_manual_scoped_in_mode(scope,now_unix_secs,self.config.mode)
    }
    pub(crate) fn start_manual_scoped_in_mode(&mut self,scope:&RecordingScope,now_unix_secs:u64,mode:RecordingMode)->Result<(),&'static str>{
        self.sync_async_state();
        if mode==RecordingMode::Off||self.config.mode==RecordingMode::Off{return Err("Enable recording in Settings first");}
        let mut grant=self.authorize_scope(scope)?;grant.mode=Some(mode);self.consent=Some(grant.clone());
        let result=self.start_manual_inner(Some(scope.app_id),now_unix_secs,grant);
        if result.is_err(){self.revoke_capture();}
        result
    }
    #[cfg(target_os="linux")]
    pub(crate) fn start_manual_scoped_with_audio(&mut self,scope:&RecordingScope,now_unix_secs:u64,
        audio:RecordingAudioReceipt)->Result<(),&'static str>{
        self.sync_async_state();
        let grant = self.authorize_scope_with_audio(scope, audio)?;
        let result=self.start_manual_inner(Some(scope.app_id),now_unix_secs,grant);
        if result.is_err(){self.revoke_capture();}
        result
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(crate) fn start_manual_scoped_with_game_audio(&mut self,scope:&RecordingScope,now_unix_secs:u64,mode:RecordingMode)->Result<(),&'static str>{
        self.sync_async_state();
        if mode==RecordingMode::Off||self.config.mode==RecordingMode::Off{return Err("Enable recording in Settings first");}
        let mut grant=self.authorize_scope(scope)?;grant.mode=Some(mode);
        if let Err(e)=grant.with_audio_intent(){self.revoke_capture();return Err(e);}
        self.consent=Some(grant.clone());
        let result=self.start_manual_inner(Some(scope.app_id),now_unix_secs,grant);
        if result.is_err(){self.revoke_capture();}result
    }
    fn start_manual_inner(&mut self, app_id:Option<u32>,now_unix_secs:u64,grant:CaptureGrant)->Result<(),&'static str> {
        self.manual_attempt_serial=self.manual_attempt_serial.saturating_add(1);
        // Even a second same-output start in the same wall-clock second
        // cannot inherit a previous attempt's presentation witness.
        self.clear_manual_transition_notices();
        self.sync_async_state();
        #[cfg(target_os="linux")]
        if self.pending_ring.is_some() || self.ring_stopping.is_some() || self.ring.is_some() {
            return Err(i18n::t!("Stop background recording first"));
        }
        let scope = grant.scope.clone();
        self.readback_scope = Some((scope.clone(), RecordingMode::Manual));
        self.start_failure = None;
        self.ring_issue = None;
        let result = self.start_manual_attempt(app_id, now_unix_secs, grant);
        if let Err(reason) = result { self.start_failure = Some((scope, reason)); }
        result
    }

    fn start_manual_attempt(&mut self, app_id:Option<u32>,now_unix_secs:u64,grant:CaptureGrant)->Result<(),&'static str> {
        #[cfg(target_os = "linux")]
        if self.pending_ring.is_some() || self.ring_stopping.is_some() || self.ring.is_some() {
            return Err(i18n::t!("Stop background recording first"));
        }
        // Clear any stale capture state if a prior recorder process exited early.
        if matches!(self.state, RecordingState::Recording { .. }) {
            #[cfg(target_os = "linux")]
            {
                let old = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(mut child) = old { child.finish(); }
            }
            self.active_output = None;
            self.active_staging = None;
            let _=preserve_capture_dir(self.capture_dir.take());
            self.state = RecordingState::Idle;
        }
        let caps = self.effective_caps()?;
        let Some(ref recorder) = caps.recorder else {
            return Err(caps.unavailable_reason_text());
        };

        if self.config.mode == RecordingMode::Off {
            return Err(i18n::t!("Enable recording in Settings first"));
        }

        #[cfg(target_os = "linux")]
        {
            // Do not let manual and background capture share an authorization.
            self.stop_ring_capture();

            let Some(ref dir) = self.recordings_dir else {
                let reason = unavailable_reason();
                self.state = RecordingState::Unavailable { reason };
                return Err(reason);
            };
            ensure_safe_directory(dir).map_err(|e| recording_io_reason(e, "Unable to access local recordings directory"))?;
            // Never silently delete permanent local recordings to make space.
            let remaining = capture_storage_remaining(dir, self.config.max_storage_bytes(), || Ok(()))
                .map_err(|e| recording_io_reason(e, "Unable to read recording usage"))?;
            if remaining==0{return Err(i18n::t!("Recording storage limit reached; review saved recordings in Media."));}
            grant.set_budget(remaining);

            let app_tag = app_id.unwrap_or(0);
            let work = Arc::new(tempfile::Builder::new().prefix(".capture-").tempdir_in(dir)
                .map_err(|e| recording_io_reason(e, "Cannot create a private recording directory"))?);
            let mut out_path = unique_clip_path(dir, "aurora_clip", app_tag, now_unix_secs);
            if caps.ffmpeg.is_none() { out_path.set_extension("mkv"); }
            let staging = work.path().join("capture.mkv");
            if !grant.valid() { return Err("Current recording authorization expired"); }
            let child = match spawn_linux_recorder(recorder,&staging,self.config.video(),grant){
                Ok(child)=>child,Err(err)=>{if is_valid_non_empty_file(&staging){let _=preserve_capture_dir(Some(work));}return Err(err);}
            };
            *self.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
            self.active_output = Some(out_path);
            self.active_staging = Some(staging);
            self.capture_dir = Some(work);
            self.state = RecordingState::Recording {
                started_unix_secs: now_unix_secs,
                app_id,
            };
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (recorder, app_id, now_unix_secs);
            let reason = caps.unavailable_reason_text();
            self.state = RecordingState::Unavailable { reason };
            Err(reason)
        }
    }

    /// Passive same-segment proof for the explicitly armed native key. The
    /// existing readiness + scoped grant still own actual capture authority.
    #[cfg(any(all(target_os="linux",target_arch="aarch64"),all(test,target_os="linux")))]
    fn manual_key_no_pending(&self)->bool{
        self.sealed_manual.is_none() && self.cover_offer.is_none()
            && self.pending_manual_close.is_none()
            && self.async_save.try_lock().is_ok_and(|s|s.in_flight==0 && s.scoped_pending.is_empty() && s.cancel_exits.is_empty())
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(crate) fn manual_key_start_ready(&self,scope:&RecordingScope)->bool{
        self.manual_attempt_serial<u64::MAX && self.running_scope().as_ref()==Some(scope)
            && self.manual_key_no_pending() && self.recording_review_ready()
            && self.scope_capability_readback(scope).is_some_and(|r|matches!(r.phase,RecordingReadbackPhase::Idle))
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(crate) fn start_manual_key(&mut self,scope:&RecordingScope,started_unix_secs:u64)->Result<u64,&'static str>{
        if !self.manual_key_start_ready(scope){return Err("Recording state changed");}
        // This is deliberately the video-only scoped start. No audio intent or
        // global mode write is available through this entry.
        self.start_manual_scoped_in_mode(scope,started_unix_secs,RecordingMode::Manual)?;
        Ok(self.manual_attempt_serial)
    }
    #[cfg(any(all(target_os="linux",target_arch="aarch64"),all(test,target_os="linux")))]
    pub(crate) fn manual_key_attempt_current(&self,scope:&RecordingScope,attempt:u64)->ManualKeyReadiness{
        let Some(grant)=self.consent.as_ref().filter(|g|
            &g.scope==scope && g.mode==Some(RecordingMode::Manual) && g.audio.is_none()) else {
            return ManualKeyReadiness::Invalid;
        };
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let video_only=grant.audio_intent.is_none();
        #[cfg(all(test,not(target_arch="aarch64")))]
        let video_only=true;
        if !manual_key_attempt_identity(scope,attempt,self.manual_attempt_serial,self.capture_scope.as_ref(),
            self.running_scope().as_ref(),video_only) {
            return ManualKeyReadiness::Invalid;
        }
        grant.manual_seen_status()
    }
    #[cfg(any(all(target_os="linux",target_arch="aarch64"),all(test,target_os="linux")))]
    pub(crate) fn manual_key_first_frame(&self,scope:&RecordingScope,attempt:u64)->ManualKeyReadiness{
        self.manual_key_first_frame_observed(scope,attempt,||{})
    }
    #[cfg(any(all(target_os="linux",target_arch="aarch64"),all(test,target_os="linux")))]
    fn manual_key_first_frame_observed(&self,scope:&RecordingScope,attempt:u64,
        before_readback:impl FnOnce())->ManualKeyReadiness{
        // All separately known pre-stop facts must still hold, even if seen
        // is contended. Unknown async-save/child results are not Busy grants.
        if !self.manual_key_no_pending() || !matches!(self.state,RecordingState::Recording{..})
            || self.ring.is_some() || self.pending_ring.is_some() || self.covered.is_some()
            || self.ring_stopping.as_ref().is_some_and(|stopping|!stopping.is_retired())
            || self.start_failure.as_ref().is_some_and(|(s,_)|s==scope)
            || self.ring_issue.as_ref().is_some_and(|issue|&issue.scope==scope) {
            return ManualKeyReadiness::Invalid;
        }
        let grant=self.manual_key_attempt_current(scope,attempt);
        if grant!=ManualKeyReadiness::Ready {return grant;}
        // Same exact scope/live grant above plus the real Healthy child
        // readback below subsume active_scope's blocking duplicate checks.
        // The unchanged actual stop/save path still revalidates active_scope.
        before_readback();
        let mut busy=false;
        let readback=self.scope_capability_readback_observed(scope,capture_exited_reason,&mut busy);
        if busy {return ManualKeyReadiness::Busy;}
        if readback.is_some_and(|r|r.sealed_replay_ms.is_none()
            && matches!(r.phase,RecordingReadbackPhase::Healthy{..})) {
            ManualKeyReadiness::Ready
        } else {ManualKeyReadiness::Invalid}
    }
    #[cfg(any(all(target_os="linux",target_arch="aarch64"),all(test,target_os="linux")))]
    fn manual_key_stop_check(&self,scope:&RecordingScope,attempt:u64,epoch:u64,
        before_readback:impl FnOnce())->Result<(),ManualKeyStopError>{
        if epoch==0 {return Err(ManualKeyStopError::Failed("Recording scope changed or expired"));}
        match self.manual_key_first_frame_observed(scope,attempt,before_readback) {
            ManualKeyReadiness::Ready=>Ok(()),
            ManualKeyReadiness::Busy=>Err(ManualKeyStopError::Busy),
            ManualKeyReadiness::Invalid=>Err(ManualKeyStopError::Failed("Recording scope changed or expired")),
        }
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(crate) fn stop_manual_key(&mut self,scope:&RecordingScope,attempt:u64,epoch:u64)
        ->Result<Option<RecordingSaveAdmission>,ManualKeyStopError>{
        // Only this check can produce Busy; the unchanged actual stop/save
        // attempt below may have stopped or even admitted publication. Any
        // error there is terminal for this key, never rearmed or retried.
        if let Err(error) = self.manual_key_stop_check(scope,attempt,epoch,||{}) {
            if matches!(error,ManualKeyStopError::Failed(_)) && epoch != 0
                && self.manual_key_attempt_current(scope,attempt) == ManualKeyReadiness::Ready
                && let Some(reason) = self.take_current_manual_fault(scope) {
                return Err(ManualKeyStopError::Failed(reason));
            }
            return Err(error);
        }
        self.stop_and_save_scoped_with_close_notice(scope,epoch).map_err(ManualKeyStopError::Failed)
    }

    /// ROOT attaches this only after consuming an explicit same-game Manual
    /// review and successfully issuing that specific start. No UI event yet.
    pub(crate) fn watch_manual_start(
        &mut self, scope: RecordingScope, login_epoch: u64, started_unix_secs: u64,
    ) {
        self.pending_manual_start = (login_epoch != 0 && scope.valid()).then_some(PendingManualStart {
            target: ManualNoticeTarget { scope, login_epoch },
            started_unix_secs,
        });
    }

    pub(crate) fn take_manual_started(
        &mut self, scope: Option<&RecordingScope>, login_epoch: u64, active: Option<&RecordingScope>,
    ) -> bool {
        let Some(pending) = self.pending_manual_start.as_ref() else { return false; };
        if !pending.target.matches(scope, login_epoch) {
            self.pending_manual_start = None;
            return false;
        }
        let expected = &pending.target.scope;
        let phase = self.scope_capability_readback(expected);
        match pending.readback(phase, active == Some(expected)) {
            ManualStartReadback::Wait => false,
            ManualStartReadback::Ready => { self.pending_manual_start = None; true }
            ManualStartReadback::Retire => { self.pending_manual_start = None; false }
        }
    }

    pub(crate) fn take_manual_closed(
        &mut self, scope: Option<&RecordingScope>, login_epoch: u64,
    ) -> Option<u64> {
        PendingManualClose::take(&mut self.pending_manual_close, scope, login_epoch)
    }

    fn clear_manual_transition_notices(&mut self) {
        self.pending_manual_start = None;
        self.pending_manual_close = None;
    }

    /// Gracefully stop the active recording on a background worker thread
    /// (SIGINT finalization + `ffmpeg -movflags +faststart` remux + quota prune),
    /// transitioning immediately to [`RecordingState::Saving`] without blocking
    /// the UI thread (`< 1 ms` lock hold).
    pub(crate) fn stop_and_save(&mut self) -> Result<Option<PathBuf>, &'static str> {
        // Unscoped legacy stop may only stop capture, never admit a new save.
        if self.capture_scope.is_some(){let _=self.stop_and_save_with_permission(false)?;return Ok(None);}
        #[cfg(test)] { return self.stop_and_save_inner().map(|v|v.map(|a|a.1)); }
        #[cfg(not(test))] { Ok(None) }
    }
    pub(crate) fn stop_and_save_scoped(&mut self,scope:&RecordingScope)->Result<Option<RecordingSaveAdmission>,&'static str>{
        self.stop_and_save_scoped_observed(scope, None)
    }

    /// The existing explicit Stop-and-save path. The one-element channel
    /// observes its original close worker; it neither delays nor owns save.
    pub(crate) fn stop_and_save_scoped_with_close_notice(
        &mut self, scope: &RecordingScope, login_epoch: u64,
    ) -> Result<Option<RecordingSaveAdmission>, &'static str> {
        if login_epoch == 0 { return self.stop_and_save_scoped(scope); }
        let (send, closed) = std::sync::mpsc::sync_channel(1);
        let admission = self.stop_and_save_scoped_observed(scope, Some(send))?;
        if let Some(ref admission) = admission {
            self.pending_manual_close = Some(PendingManualClose {
                target: ManualNoticeTarget { scope: admission.scope.clone(), login_epoch },
                job_id: admission.job_id,
                closed,
            });
        }
        Ok(admission)
    }

    /// A worker may have failed after its first frame but before Stop was
    /// polled. Consume that original attempt through the same no-publish
    /// reconciliation; never relax active_scope() to admit an exited source.
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    fn take_current_manual_fault(&mut self, scope: &RecordingScope) -> Option<&'static str> {
        if self.capture_scope.as_ref() != Some(scope) || self.running_scope().as_ref() != Some(scope)
            || !self.consent.as_ref().is_some_and(|g| &g.scope == scope && g.mode == Some(RecordingMode::Manual) && g.valid()) {
            return None;
        }
        self.child.get_mut().unwrap_or_else(|error| error.into_inner()).as_ref()?.manual_terminal_fault()?;
        self.reconcile_early_exit()
    }

    fn stop_and_save_scoped_observed(
        &mut self, scope: &RecordingScope, close_observer: Option<std::sync::mpsc::SyncSender<u64>>,
    ) -> Result<Option<RecordingSaveAdmission>, &'static str> {
        if self.capture_scope.as_ref()!=Some(scope){return Err("Recording scope changed");}
        if self.active_scope().as_ref()!=Some(scope){
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            if let Some(reason) = self.take_current_manual_fault(scope) { return Err(reason); }
            return Err("No first approved recording frame");
        }
        let stopped=self.stop_and_save_with_close_observer(true, close_observer)?;
        Ok(stopped.map(|(job_id,expected_path)|RecordingSaveAdmission{job_id,expected_path,scope:scope.clone()}))
    }
    #[cfg(test)]
    fn stop_and_save_inner(&mut self)->Result<Option<(u64,PathBuf)>,&'static str>{
        self.stop_and_save_with_permission(true)
    }
    fn stop_and_save_with_permission(&mut self,allow_publish:bool)->Result<Option<(u64,PathBuf)>,&'static str>{
        self.stop_and_save_with_close_observer(allow_publish, None)
    }

    fn stop_and_save_with_close_observer(
        &mut self, allow_publish: bool, close_observer: Option<std::sync::mpsc::SyncSender<u64>>,
    ) -> Result<Option<(u64, PathBuf)>, &'static str> {
        match self.stop_and_save_detailed(allow_publish, close_observer) {
            ManualStopOutcome::Idle => Ok(None),
            ManualStopOutcome::Launched { job_id, expected, .. } => {
                Ok(expected.map(|p| (job_id, p)))
            }
            ManualStopOutcome::SpawnFailed { reason, .. } => Err(reason),
        }
    }

    fn stop_and_save_detailed(
        &mut self, allow_publish: bool, close_observer: Option<std::sync::mpsc::SyncSender<u64>>,
    ) -> ManualStopOutcome {
        self.clear_manual_transition_notices();
        #[cfg(not(target_os = "linux"))]
        let _ = close_observer;
        self.sync_async_state();
        #[cfg(target_os = "linux")]
        if self.ring.is_some() || self.pending_ring.is_some() {
            self.stop_background_capture();
            return ManualStopOutcome::Idle;
        }
        if !matches!(self.state, RecordingState::Recording { .. }) {
            return ManualStopOutcome::Idle;
        }
        let requested_app_id = match self.state { RecordingState::Recording { app_id, .. } => app_id, _ => None };
        let receipt_scope=self.capture_scope.take();
        #[cfg(target_os="linux")]
        let allow_publish=allow_publish && receipt_scope.as_ref().is_none_or(|scope|
            self.running_scope().as_ref()==Some(scope)
                && self.consent.as_ref().is_some_and(|grant|grant.fence_manual_stop(scope)));
        // The explicit same-scope stop above can finish only an already
        // admitted private packet. Scope loss/Off/other hard stops have no
        // such exception and never get a publication permit.
        #[cfg(target_os="linux")]
        let admitted_budget=self.consent.as_ref().map_or(0,CaptureGrant::budget);
        #[cfg(target_os="linux")]
        let admitted_total=self.consent.as_ref().map_or(0,CaptureGrant::storage_ceiling);
        let manual_tail=if let Some(g)=self.consent.take(){
            if allow_publish && g.explicit_pcm_tail_current(){Some(g.manual_pcm.clone())}
            else{g.revoke();None}
        }else{None};
        self.state = RecordingState::Saving;

        let output = self.active_output.take();
        let staging = self.active_staging.take();
        let capture_dir = Arc::new(Mutex::new(self.capture_dir.take()));
        let worker_dir=capture_dir.clone();
        let recordings_dir = self.recordings_dir.clone();
        #[cfg(target_os="linux")]
        let quota=recordings_dir.as_deref().map(|root|self.publication_quota(root,admitted_total,admitted_budget));
        let ffmpeg = self.ffmpeg_for_finalization();
        let async_save = Arc::clone(&self.async_save);
        #[cfg(target_os = "linux")]
        let child_slot = Arc::new(Mutex::new(self.child.lock().unwrap_or_else(|e| e.into_inner()).take()));
        #[cfg(target_os = "linux")]
        let worker_child = child_slot.clone();

        {
            let mut guard = async_save.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = guard.in_flight.saturating_add(1);
            guard.clear_error();
        }

        let expected = output.clone();
        let receipt_path = expected.clone();
        let job_id = next_recording_save_job();
        let permit=PublicationPermit::new().for_manual_pcm_tail(manual_tail);
        let permit = if receipt_scope.is_some() { permit.for_managed_save() } else { permit };
        if !allow_publish{permit.revoke();}
        let job_control = permit.4.clone();
        let rollback_permit = permit.clone();
        if let Some(scope)=receipt_scope.clone(){
            let mut s=async_save.lock().unwrap_or_else(|e|e.into_inner());
            s.scoped_pending.insert(job_id,scope);s.save_permits.insert(job_id,permit.clone());
        }
        let worker_scope=receipt_scope.clone();
        #[cfg(test)]
        let forced_spawn_fail = std::mem::take(&mut self.fail_save_worker_spawn);
        #[cfg(not(test))]
        let forced_spawn_fail = false;
        let spawn = if forced_spawn_fail {
            Err(io::Error::other("injected save worker spawn failure"))
        } else {
            std::thread::Builder::new()
                .name("aurora-rec-save".into())
                .spawn(move || {
                    let staging_lease=worker_dir.lock().unwrap_or_else(|e|e.into_inner()).take();
                    #[cfg(target_os = "linux")]
                    let result = finalize_manual_recording_with_permit(
                        worker_child.lock().unwrap_or_else(|e| e.into_inner()).take(),
                        staging,
                        output,
                        recordings_dir,
                        ffmpeg,
                        &permit,worker_scope.as_ref(),job_id,quota,close_observer,
                    );
                    #[cfg(not(target_os = "linux"))]
                    let result = {
                        let _ = (staging, recordings_dir, ffmpeg);
                        let _=output;
                        Err("Recording encoder unavailable on this device")
                    };
                    let (result,ms,recovery)=match result{
                        #[cfg(target_os="linux")]
                        Ok(clip)=>{
                            // A successfully linked MP4 or fallback MKV remains a
                            // real budget entry even if indexing/cleanup failed.
                            drop(staging_lease);
                            checked_saved_result(clip,worker_scope.as_ref(),job_id)
                        }
                        #[cfg(not(target_os="linux"))]
                        Ok((path,ms))=>(Ok(Some(path)),Some(ms),None),
                        Err(e)=>(Err(e),None,if allow_publish && permit.preserve_manual_private_source(e) {
                            preserve_capture_dir(staging_lease)
                        }else{None}),
                    };
                    record_scoped_save_receipt(&async_save,job_id,requested_app_id,receipt_path,worker_scope,result,ms,recovery);
                })
        };

        if let Ok(thread) = spawn {
            if let Some(control) = job_control { control.attach_worker(thread); }
            ManualStopOutcome::Launched {
                job_id,
                scope: receipt_scope,
                expected,
            }
        } else {
            rollback_permit.revoke();
            #[cfg(target_os = "linux")]
            if let Some(mut child) = child_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                child.finish();
            }
            let staging=capture_dir.lock().unwrap_or_else(|e|e.into_inner()).take();
            let recovery=if allow_publish{preserve_capture_dir(staging)}else{None};
            record_scoped_save_receipt(&self.async_save,job_id,requested_app_id,expected,receipt_scope.clone(),Err("Failed to spawn recording save worker"),None,recovery.clone());
            self.sync_async_state();
            ManualStopOutcome::SpawnFailed {
                job_id,
                scope: receipt_scope,
                reason: "Failed to spawn recording save worker",
                recovery_path: recovery,
            }
        }
    }

    /// Save the most recent `duration_secs` from the authorized rolling ring
    /// without stopping that same session, into the recording directory on a
    /// background worker thread (`< 1 ms` UI lock hold), producing a valid
    /// `-movflags +faststart` `.mp4` clip.
    pub(crate) fn save_recent_clip(&mut self, _duration_secs:u32,_app_id:Option<u32>) -> Result<PathBuf,&'static str> {
        Err("Use the authorized current game replay request")
    }
    pub(crate) fn save_recent_clip_scoped(&mut self,scope:&RecordingScope,duration_secs:u32)->Result<RecordingSaveAdmission,&'static str>{
        self.save_recent_clip_scoped_window(scope, duration_secs, None)
    }
    pub(crate) fn save_recent_clip_scoped_at(&mut self, scope: &RecordingScope, duration_secs: u32, pressed_at: Instant)
        -> Result<RecordingSaveAdmission, &'static str>
    {
        self.save_recent_clip_scoped_window(scope, duration_secs, Some(pressed_at))
    }
    fn save_recent_clip_scoped_window(&mut self,scope:&RecordingScope,duration_secs:u32,pressed_at:Option<Instant>)->Result<RecordingSaveAdmission,&'static str>{
        self.sync_async_state();
        if self.active_scope().as_ref()!=Some(scope){return Err("Recording scope changed or expired");}
        #[cfg(not(target_os="linux"))] {let _=(duration_secs,pressed_at);Err(unavailable_reason())}
        #[cfg(target_os="linux")] {
            let ring=self.ring.as_ref().filter(|r|r.healthy())
                .ok_or("No active replay buffer; start background recording first")?;
            if duration_secs==0{return Err("Empty replay interval");}
            let seconds = duration_secs.min(DEFAULT_CLIP_DURATION_SECS);
            let read = if let Some(press) = pressed_at {
                ring.ledger.admit_press(seconds, Instant::now(), press)?
            } else { ring.ledger.admit(seconds)? };
            let directory=ring.directory.clone();
            let expected_audio=ring.expected_audio;
            let grant=self.consent.as_ref().filter(|grant| &grant.scope==scope && grant.valid())
                .ok_or("Recording scope changed or expired")?;
            let limits=(grant.storage_ceiling(),grant.budget());
            self.enqueue_replay(scope,read,directory,expected_audio,limits,PublicationPermit::new())
        }
    }
    /// Only the trusted, synchronous ordinary-cover edge may reach this
    /// transition. It creates no ticket and never resumes the capture.
    pub(crate) fn fence_replay_for_cover(&mut self, scope: &RecordingScope) {
        self.fence_background_edge(scope,false);
    }

    /// An explicit, trusted pre-presentation edge only; a covered poll cannot
    /// construct this capability. Existing callers retain their job-only fence.
    pub(crate) fn fence_replay_offer_for_cover(&mut self, scope:&RecordingScope) {
        self.fence_background_edge(scope,true);
    }

    fn fence_background_edge(&mut self,scope:&RecordingScope,offer:bool) {
        #[cfg(target_os="linux")]
        {
            if offer && !self.background_armed && self.covered_replay_scope()==Some(scope) {
                return; // repeated drawer edge neither refreshes nor recreates
            }
            self.poll_ring_start();
            if self.background_armed && self.active_scope().as_ref()==Some(scope)
                && self.effective_capture_mode()==RecordingMode::Background {
                let fenced=self.ring.as_ref().zip(self.consent.as_ref()).and_then(|(ring,grant)|{
                    let (cutoff,mut state)=grant.fence_background_cover(scope,&ring.ledger,Instant::now)?;
                    let jobs=self.async_save.lock().ok()?;
                    let carried=jobs.carry_precover_replays(scope,&ring.ledger,&state,cutoff);
                    let expires=cutoff+Duration::from_secs(20);
                    // An already-admitted job owns its prior cut. Do not mint
                    // an alternative right even when that job is now draining.
                    let new_offer=if offer && jobs.in_flight==0 && jobs.scoped_pending.is_empty()
                        && jobs.save_permits.is_empty() && grant.budget()>0 {
                        ring.ledger.pin_covered_tail(&mut state,cutoff,expires).map(|read|CoveredReplayOffer {
                            scope:scope.clone(), expires, configured_mode:self.config.mode,
                            ceiling:grant.storage_ceiling(), budget:grant.budget(),audio:ring.expected_audio,
                            permit:PublicationPermit::through(Some(expires)),source:Some((read,ring.directory.clone())),
                        })
                    } else {None};
                    Some((carried,new_offer))
                });
                // Even failure to pin/fence removes this pre-cover observation.
                self.observed=None;
                if let Some((carried,new_offer))=fenced {
                    let until=carried.or_else(||new_offer.as_ref().map(|o|o.expires));
                    self.cover_offer=new_offer;
                    self.covered=until.map(|expires|CoveredRecordingScope{scope:scope.clone(),expires,background_replay:true});
                    if until.is_some() { self.stop_background_capture_source(); return; }
                }
            }
            self.clear_sealed_replay();
            self.stop_background_capture();
        }
        #[cfg(not(target_os="linux"))]
        let _=(scope,offer);
    }

    pub(crate) fn covered_replay_offer_ms(&self,scope:&RecordingScope)->Option<u64> {
        #[cfg(target_os="linux")]
        {
            let offer=self.cover_offer.as_ref()?;
            if &offer.scope!=scope || self.covered_replay_scope()!=Some(scope) || self.observed.is_some()
                || self.capture_scope.is_some() || self.background_armed || self.config.mode==RecordingMode::Off
                || self.config.mode!=offer.configured_mode || !offer.permit.not_expired() {return None;}
            let (read,_)=offer.source.as_ref()?;
            let state=read.ledger.state.try_lock().ok()?;
            if !state.source_stopped || state.error.is_some() || !state.capture_wake_current() {return None;}
            read.end.checked_sub(read.begin).filter(|ms|*ms>0)
        }
        #[cfg(not(target_os="linux"))]
        { let _=scope;None }
    }

    #[cfg(target_os="linux")]
    pub(crate) fn covered_replay_source_witness(&self, scope: &RecordingScope)
        -> Option<CoveredReplaySourceWitness>
    {
        let offer = self.cover_offer.as_ref()?;
        if &offer.scope != scope || self.covered_replay_scope() != Some(scope)
            || self.observed.is_some() || self.capture_scope.is_some() || self.background_armed
            || self.config.mode == RecordingMode::Off || self.config.mode != offer.configured_mode
            || !offer.permit.not_expired()
        {
            return None;
        }
        // The source still being in its sole original slot proves that no
        // handoff took it. Do not infer this from the wording of an error.
        let retained = offer.source.as_ref().and_then(|(read, _)| read.ticket.as_ref());
        CoveredReplaySourceWitness::retained(scope, offer.expires, retained)
    }

    pub(crate) fn save_covered_replay_scoped(&mut self,scope:&RecordingScope,duration_secs:u32)
        ->Result<RecordingSaveAdmission,&'static str> {
        #[cfg(target_os="linux")]
        {
            if duration_secs==0 {return Err("Empty replay interval");}
            self.covered_replay_offer_ms(scope).ok_or("No current sealed replay offer")?;
            let offer=self.cover_offer.as_ref().ok_or("No current sealed replay offer")?;
            let (read, _) = offer.source.as_ref().ok_or("Sealed replay offer already consumed")?;
            let ticket = read.ticket.as_ref().ok_or("No live replay read ticket")?;
            let (audio,limits,permit)=(offer.audio,(offer.ceiling,offer.budget),offer.permit.clone());
            // Capability/cache and budget refusals are not dispatches. Keep
            // the sole source in the offer until these checks succeed.
            let prepared = self.prepare_replay_export(limits)?;
            {
                let status = self.async_save.try_lock().map_err(|_| "Replay save is busy")?;
                status.check_replay_admission(scope, ticket, &permit)?;
            }
            self.covered_replay_offer_ms(scope).ok_or("No current sealed replay offer")?;
            let mut offer=self.cover_offer.take().ok_or("No current sealed replay offer")?;
            let Some((mut read,directory))=offer.source.take() else {
                permit.revoke();
                self.covered = None;
                return Err("Sealed replay offer already consumed");
            };
            // From this point a source was handed off; even an error must not
            // resurrect it. The final admission and publisher recheck below.
            if let Err(reason) = read.restrict_cover_tail(duration_secs) {
                permit.revoke();
                self.covered = None;
                return Err(reason);
            }
            let result = self.enqueue_prepared_replay(scope,read,directory,audio,permit.clone(),prepared);
            if result.is_err() {
                permit.revoke();
                self.covered = None;
            }
            result
        }
        #[cfg(not(target_os="linux"))]
        {let _=(scope,duration_secs);Err(unavailable_reason())}
    }

    #[cfg(target_os="linux")]
    fn cancel_cover_offer(&mut self) {
        if let Some(offer)=self.cover_offer.take() {
            offer.permit.revoke();
            self.covered=None; // an offer never coexists with a carried prior job
        }
    }

    /// A covered scope can also belong solely to an already-admitted job.
    /// This observation alone is never a save UI capability.
    pub(crate) fn covered_replay_scope(&self) -> Option<&RecordingScope> {
        #[cfg(target_os="linux")]
        { self.covered.as_ref().filter(|cover| cover.background_replay && Instant::now() < cover.expires)
            .map(|cover| &cover.scope) }
        #[cfg(not(target_os="linux"))]
        { None }
    }
    /// Only on a proven ordinary same-instance overlay BEFORE it appears.
    /// The capture grant is revoked synchronously; private drain is not save.
    pub(crate) fn seal_manual_for_cover(&mut self,scope:&RecordingScope)->Result<u64,&'static str>{
        #[cfg(not(target_os="linux"))] {let _=scope;Err(unavailable_reason())}
        #[cfg(target_os="linux")] {
            if let Some(ticket)=self.sealed_manual_ticket(scope){return Ok(ticket);}
            if self.background_armed || !matches!(self.state,RecordingState::Recording{..})
                || self.active_scope().as_ref()!=Some(scope) {
                self.observe_running_scope(None);return Err("No current manual recording to stop");
            }
            let remaining=self.consent.as_ref().map_or(0,CaptureGrant::budget);
            let storage_ceiling=self.consent.as_ref().map_or(0,CaptureGrant::storage_ceiling)
                .min(self.config.max_storage_bytes());
            if !self.consent.as_ref().is_some_and(CaptureGrant::fence_ordinary_cover){
                self.observe_running_scope(None);return Err("Manual recording authorization expired");
            }
            self.revoke_save_permits();self.revoke_capture();self.observed=None;
            self.state=RecordingState::Idle;
            let mut child=self.child.lock().unwrap_or_else(|e|e.into_inner()).take()
                .ok_or("No active recording source")?;
            let directory=self.capture_dir.take().ok_or("Recording source unavailable")?;
            let staging=self.active_staging.take().ok_or("Recording source unavailable")?;
            let output=self.active_output.take().ok_or("Recording output unavailable")?;
            let guard=directory.clone();let part=staging.clone();
            let closed=std::thread::Builder::new().name("aurora-rec-cover-close".into()).spawn(move||{
                let _guard=guard;
                let receipt=child.close_manual()?;
                let stamp=TrimSourceStamp::read(&part)?;
                if stamp.len==0 || stamp.len>remaining{return Err("No recording within the current quota");}
                Ok((stamp,receipt))
            }).map_err(|_|"Could not close the recording")?;
            let ticket=next_recording_save_job();let expires=Instant::now()+Duration::from_secs(20);
            self.covered=Some(CoveredRecordingScope { scope:scope.clone(), expires, background_replay:false });
            self.sealed_manual=Some(SealedManual{scope:scope.clone(),ticket,expires,directory,
                staging,output,max_bytes:storage_ceiling,remaining,closed});
            Ok(ticket)
        }
    }
    pub(crate) fn sealed_manual_ticket(&self,scope:&RecordingScope)->Option<u64>{
        #[cfg(target_os="linux")] {return self.sealed_manual.as_ref()
            .filter(|s|&s.scope==scope&&Instant::now()<s.expires).map(|s|s.ticket);}
        #[cfg(not(target_os="linux"))] {let _=scope;None}
    }
    pub(crate) fn discard_sealed_manual(&mut self,scope:&RecordingScope,ticket:u64)->bool{
        #[cfg(target_os="linux")] {
            if self.sealed_manual_ticket(scope)==Some(ticket){self.sealed_manual=None;return true;}
        }
        let _=(scope,ticket);false
    }
    pub(crate) fn save_sealed_manual(&mut self,scope:&RecordingScope,ticket:u64)
        ->Result<RecordingSaveAdmission,&'static str>{
        #[cfg(not(target_os="linux"))] {let _=(scope,ticket);Err(unavailable_reason())}
        #[cfg(target_os="linux")] {
            if self.sealed_manual_ticket(scope)!=Some(ticket){return Err("Manual recording ticket expired or changed");}
            let root=self.recordings_dir.clone().ok_or("Recording directory unavailable")?;
            // Do not consume a still-valid sealed ticket while tools are
            // being checked or missing; it remains eligible for a user retry.
            let ffmpeg = match &self.backend_override {
                Some(caps) => caps.ffmpeg.clone(),
                None => Some(checked_backend_discovery()?.tools.paths()?.0.to_owned()),
            };
            let frozen=self.sealed_manual.take().ok_or("Manual recording was already consumed")?;
            let quota=self.publication_quota(&root,frozen.max_bytes,frozen.remaining);
            let recovery_lease=frozen.directory.clone();
            let permit=PublicationPermit::through(Some(frozen.expires)).for_managed_save();
            let job_control=permit.4.clone();
            let rollback_permit=permit.clone();
            let admission=RecordingSaveAdmission{scope:scope.clone(),job_id:ticket,expected_path:frozen.output.clone()};
            let shared=self.async_save.clone();
            {
                let mut st=shared.lock().unwrap_or_else(|e|e.into_inner());
                st.in_flight+=1;st.scoped_pending.insert(ticket,scope.clone());st.save_permits.insert(ticket,permit.clone());
            }
            let save_scope=scope.clone();let expected=admission.expected_path.clone();
            let spawned=std::thread::Builder::new().name("aurora-rec-cover-save".into()).spawn(move||{
                let source_lease=frozen.directory;
                permit.advance_save_job(SaveJobPhase::ClosingSource);
                let result=(||{
                    let (stamp,receipt)=frozen.closed.join().map_err(|_|"Recording close worker failed")??;
                    if stamp!=TrimSourceStamp::read(&frozen.staging)?||stamp.len>frozen.remaining{
                        return Err("Sealed recording source changed");
                    }
                    publish_closed_manual(receipt,Some(frozen.staging),Some(frozen.output),
                        Some(root),ffmpeg,&permit,Some(&save_scope),ticket,Some(stamp),Some(quota))
                })();
                let (path,ms,recovery)=match result {
                    Ok(clip)=>{drop(source_lease);checked_saved_result(clip,Some(&save_scope),ticket)}
                    Err(reason)=>(Err(reason),None,if permit.preserve_manual_private_source(reason){
                        preserve_capture_dir(Some(source_lease))
                    }else{None}),
                };
                record_scoped_save_receipt(&shared,ticket,Some(save_scope.app_id),Some(expected),
                    Some(save_scope),path,ms,recovery);
            });
            if let Ok(thread) = spawned {
                if let Some(control) = job_control { control.attach_worker(thread); }
            } else {
                rollback_permit.revoke();
                record_scoped_save_receipt(&self.async_save,ticket,Some(scope.app_id),Some(admission.expected_path.clone()),
                    Some(scope.clone()),Err("Could not start recording save"),None,preserve_capture_dir(Some(recovery_lease)));
                return Err("Could not start recording save");
            }
            self.state=RecordingState::Saving;Ok(admission)
        }
    }
    /// Call on logout/handoff even if visual observation remains None.
    pub(crate) fn clear_sealed_replay(&mut self){
        self.clear_manual_transition_notices();
        #[cfg(target_os="linux")]
        { self.revoke_save_permits();self.cancel_cover_offer();self.sealed_manual=None;self.covered=None; }
    }
    #[cfg(target_os="linux")]
    fn enqueue_replay(&mut self,scope:&RecordingScope,read:ReplayReadLease,directory:Arc<tempfile::TempDir>,
        expected_audio:bool, limits:(u64,u64), permit:PublicationPermit)->Result<RecordingSaveAdmission,&'static str>{
        read.ticket.as_ref().ok_or("No live replay read ticket")?;
        let prepared = self.prepare_replay_export(limits)?;
        self.enqueue_prepared_replay(scope, read, directory, expected_audio, permit, prepared)
    }
    #[cfg(target_os="linux")]
    fn prepare_replay_export(&self, limits: (u64,u64)) -> Result<PreparedReplayExport, &'static str> {
        let (caps, probe) = match &self.backend_override {
            Some(caps) => (caps.clone(), find_executable_in_path("ffprobe")
                .ok_or("Replay duration validation requires ffprobe")?),
            None => {
                let found = checked_backend_discovery()?;
                let probe = found.tools.paths()?.1.to_owned();
                (found.caps, probe)
            }
        };
        let Some(RecorderBackend::NativeGameCaptureFfmpeg{ffmpeg,encoder})=caps.recorder
            else{return Err("Scoped clip export requires the native recording backend");};
        let dir=self.recordings_dir.clone().ok_or(unavailable_reason())?;
        let quota=self.publication_quota(&dir,limits.0,limits.1);
        // No disk inventory on the admission/UI lane. The worker checks
        // available capacity before encoding and the exact size at publish.
        if quota.admitted_clip==0 || quota.admitted_total==0 {
            return Err("Recording storage limit reached");
        }
        Ok(PreparedReplayExport { ffmpeg, probe, encoder, dir, quota })
    }

    #[cfg(target_os="linux")]
    fn enqueue_prepared_replay(&mut self, scope: &RecordingScope, read: ReplayReadLease,
        directory: Arc<tempfile::TempDir>, expected_audio: bool, permit: PublicationPermit,
        prepared: PreparedReplayExport) -> Result<RecordingSaveAdmission, &'static str>
    {
        let ticket = read.ticket.clone().ok_or("No live replay read ticket")?;
        let PreparedReplayExport { ffmpeg, probe, encoder, dir, quota } = prepared;
        let expected=unique_clip_path(&dir,"aurora_replay",scope.app_id,now_unix_secs());
        let job_id=next_recording_save_job();
        let admission=RecordingSaveAdmission{job_id,expected_path:expected.clone(),scope:scope.clone()};
        let permit=permit.for_managed_save();
        let job_control=permit.4.clone();
        let rollback_permit=permit.clone();
        let shared=self.async_save.clone();let worker_shared=shared.clone();
        let worker_scope=scope.clone();let worker_path=expected.clone();
        {
            let mut status=shared.lock().unwrap_or_else(|e|e.into_inner());
            status.check_replay_admission(scope, &ticket, &permit)?;
            status.in_flight+=1;status.scoped_pending.insert(job_id,scope.clone());
            status.save_permits.insert(job_id,permit.clone());
            status.replay_reads.insert(job_id,ticket);
        }
        let spawn=std::thread::Builder::new().name("aurora-rec-scoped-tail".into()).spawn(move||{
            permit.advance_save_job(SaveJobPhase::PreparingSource);
            // The real worker uses the cached selected pair and rechecks that
            // pair before touching an output. It cannot fall back to a new,
            // unverified encoder or verifier after admission.
            let ready = if encoder == VideoEncoder::V4l2 {
                replay_encoder_key(&ffmpeg, &|| permit.valid())
            } else {
                probe_media_tool(&ffmpeg).map(|_| None).map_err(|e| e.reason(false))
            }.and_then(|key| probe_media_tool(&probe).map(|_| key).map_err(|e| e.reason(true)));
            let result = ready.and_then(|key|
                export_live_tail(&ffmpeg,&probe,encoder,key,read,directory,&dir,&worker_path,&permit,&worker_scope,job_id,&quota,expected_audio));
            let (path,ms,recovery)=match result{
                Ok(clip)=>checked_saved_result(clip,Some(&worker_scope),job_id),
                Err(e)=>(Err(e),None,None),
            };
            record_scoped_save_receipt(&worker_shared,job_id,Some(worker_scope.app_id),
                Some(worker_path),Some(worker_scope),path,ms,recovery);
        });
        if let Ok(thread) = spawn {
            if let Some(control) = job_control { control.attach_worker(thread); }
        } else {
            rollback_permit.revoke();
            record_scoped_save_receipt(&shared,job_id,Some(scope.app_id),Some(expected),Some(scope.clone()),
                Err("Failed to spawn clip export worker"),None,None);
            return Err("Failed to spawn clip export worker");
        }
        Ok(admission)
    }
    #[cfg(test)]
    fn save_recent_clip_fixture(
        &mut self,
        duration_secs: u32,
        app_id: Option<u32>,
    ) -> Result<PathBuf, &'static str> {
        self.sync_async_state();
        let clamped_dur = duration_secs.clamp(1, 3600);
        let caps = self.effective_caps()?;
        let Some(ffmpeg) = caps.ffmpeg.clone() else {
            if caps.recorder.is_none() {
                self.state = RecordingState::Unavailable { reason: caps.unavailable_reason_text() };
            }
            return Err(i18n::t!("Clip export requires ffmpeg"));
        };
        let Some(ref dir) = self.recordings_dir else {
            return Err(unavailable_reason());
        };
        if ensure_safe_directory(dir).is_err() {
            return Err("Unable to access local recordings directory");
        }

        if self.config.mode == RecordingMode::Off {
            return Err(i18n::t!("Enable recording in Settings first"));
        }
        if self.budget_usage_snapshot().is_some_and(|r| r.is_ok_and(|u|u.saved_bytes>=self.config.max_storage_bytes())) {
            return Err(i18n::t!("Recording storage limit reached; review saved recordings in Media."));
        }
        // Snapshot only closed fragments from the live, opted-in session. A lease
        // keeps its private directory alive until the export worker has finished.
        #[cfg(target_os = "linux")]
        let lease = self.ring.as_ref().map(|r| r.directory.clone());
        #[cfg(not(target_os = "linux"))]
        let lease: Option<Arc<tempfile::TempDir>> = None;
        let manual_lease = self.capture_dir.clone();
        let mut sources = Vec::new();
        if let Some(session) = &lease {
            sources = select_recent_ring_segments(session.path(), clamped_dur.saturating_add(RING_SEGMENT_SECS));
            sources.pop(); // newest fragment is still being written
        } else if let Some(active) = self.active_staging.clone().or_else(|| self.active_output.clone())
            .filter(|p| (p.parent() == Some(dir.as_path()) || p.parent() == manual_lease.as_ref().map(|d| d.path())) && is_valid_non_empty_file(p)) {
            sources.push(active);
        }
        if sources.is_empty() {
            return Err(i18n::t!("No replay segments have been recorded yet"));
        }

        let ts = now_unix_secs();
        let app_tag = app_id.unwrap_or(0);
        let out_path = unique_clip_path(dir, "aurora_replay", app_tag, ts);
        let dir_owned = dir.clone();
        let max_bytes = self.config.max_storage_bytes();
        let async_save = Arc::clone(&self.async_save);

        if !self.is_recording() {
            self.state = RecordingState::Saving;
        }
        {
            let mut guard = async_save.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = guard.in_flight.saturating_add(1);
            guard.clear_error();
        }

        let expected = out_path.clone();
        let receipt_path = Some(expected.clone());
        let job_id = next_recording_save_job();
        let spawn = std::thread::Builder::new()
            .name("aurora-rec-replay".into())
            .spawn(move || {
                let _session_lease = (lease, manual_lease);
                let res = export_recent_clip_worker(
                    &ffmpeg,
                    &sources,
                    clamped_dur,
                    &dir_owned,
                    &out_path,
                    max_bytes,
                )
                .map(Some);
                record_async_save_receipt(&async_save, job_id, app_id, receipt_path, res);
            });

        if spawn.is_err() {
            let remaining = {
                let mut guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
                guard.in_flight = guard.in_flight.saturating_sub(1);
                guard.note_error("Failed to spawn clip export worker", None);
                guard.in_flight
            };
            if remaining == 0 && !self.is_recording() {
                self.state = RecordingState::Idle;
            }
            return Err("Failed to spawn clip export worker");
        }

        Ok(expected)
    }

    /// Export a proved half-open video range without rewriting the source.
    /// Strictly rejects invalid ranges (`start >= end`), symlink traversal, and
    /// non-regular files. Never modifies `source` or any Steam VDF.
    #[cfg(test)]
    pub(crate) fn trim_clip_local(
        source: &Path,
        range: ClipTrimRange,
    ) -> Result<PathBuf, &'static str> {
        // Validate the range before attempting any I/O or creating a source
        // identity. An invalid range has the same localized result on every
        // platform, even for a relative or missing source path.
        if !range.is_valid() {
            return Err(i18n::t!("Trim start must be earlier than trim end"));
        }
        Self::trim_clip_local_checked(source,TrimSourceStamp::read(source)?,range)
    }
    #[cfg(test)]
    pub(crate) fn trim_clip_local_checked(source:&Path, expected:TrimSourceStamp, range:ClipTrimRange)->Result<PathBuf,&'static str>{
        Self::trim_clip_inner(source,expected,range.into(),None,||true)
    }
    #[cfg(target_os="linux")]
    pub(crate) fn trim_clip_owned(source:&Path,expected:TrimSourceStamp,range:impl Into<ClipTrimRangeMs>,asset:&RecordingAssetReceipt,
        job_id:u64,permit:&PublicationPermit,cancelled:&AtomicBool,quota:&PublicationQuota,
        published:&OnceLock<PathBuf>)->Result<PathBuf,&'static str>{
        if cancelled.load(Ordering::Acquire)||!permit.valid()||asset.path!=source||asset.stamp!=expected
            || !asset.scope.valid() || job_id==0 || job_id==asset.job_id{
            return Err("Recording source authorization changed");
        }
        Self::trim_clip_inner(source,expected,range.into(),Some((asset,job_id,permit,quota,published)),||
            !cancelled.load(Ordering::Acquire)&&permit.not_expired())
    }
    fn resolved_trim_source_duration_ms(
        actual_duration: Option<u64>,
        owned_duration_ms: Option<u64>,
    ) -> Option<u64> {
        match (actual_duration.filter(|&ms| ms > 0), owned_duration_ms) {
            (Some(measured), Some(asset_ms)) if asset_ms > 0 => Some(measured.min(asset_ms)),
            (Some(_), Some(_)) => None,
            (None, Some(asset_ms)) => (asset_ms > 0).then_some(asset_ms),
            (Some(measured), None) => Some(measured),
            (None, None) => None,
        }
    }

    fn trim_clip_inner(source:&Path,expected:TrimSourceStamp,range:ClipTrimRangeMs,
        owner:Option<(&RecordingAssetReceipt,u64,&PublicationPermit,&PublicationQuota,&OnceLock<PathBuf>)>,
        current:impl Fn()->bool)->Result<PathBuf,&'static str>{
        if range.end_ms <= range.start_ms {
            return Err(i18n::t!("Trim start must be earlier than trim end"));
        }
        if range.end_ms > ClipTrimRangeMs::MAX_MS {
            return Err(i18n::t!("Trim end exceeds source duration"));
        }
        let root = default_recordings_dir().ok_or_else(|| i18n::t!("Local recording directory is unavailable"))?;
        Self::trim_clip_in_root(&root, source, expected, range, owner, current)
    }

    fn trim_clip_in_root(root:&Path,source:&Path,expected:TrimSourceStamp,range:ClipTrimRangeMs,
        owner:Option<(&RecordingAssetReceipt,u64,&PublicationPermit,&PublicationQuota,&OnceLock<PathBuf>)>,
        current:impl Fn()->bool)->Result<PathBuf,&'static str>{
        if range.end_ms <= range.start_ms {
            return Err(i18n::t!("Trim start must be earlier than trim end"));
        }
        if range.end_ms > ClipTrimRangeMs::MAX_MS {
            return Err(i18n::t!("Trim end exceeds source duration"));
        }
        let validated = validate_trim_source(root, source)?;
        ensure_safe_directory(root).map_err(|e| recording_io_reason(e, i18n::t!("Unsafe recordings directory")))?;
        let before = TrimSourceStamp::read(&validated)?;
        if before!=expected{return Err(i18n::t!("Clip source changed before export"));}
        if !current() { return Err("Recording source authorization changed"); }
        #[cfg(target_os="linux")]
        let mut original = if let Some((asset,_,permit,quota,_))=owner {
            const CHANGED: &str = "Recording source authorization changed";
            if !permit.valid() || read_published_asset(root,asset.scope.account,asset.job_id).as_ref()!=Some(asset) {
                return Err(CHANGED);
            }
            let used=saved_recording_usage(root).map_err(|e|recording_io_reason(e,"Recording quota unavailable"))?.saved_bytes;
            quota.check(used,1)?;
            let mut file=open_trim_asset(asset).map_err(|_|CHANGED)?;
            if digest_open_asset(&mut file,&validated,before,&current).ok().as_deref()!=Some(asset.sha256.as_str()){
                return Err(CHANGED);
            }
            Some(file)
        } else { None };
        #[cfg(target_os="linux")]
        let actual_duration = original.as_mut().map_or_else(||trim_duration_ms(&validated),
            |file|local::media_manager::clip_trim_limit_ms(file));
        #[cfg(not(target_os="linux"))]
        let actual_duration = trim_duration_ms(&validated);
        // A container header is only an admission ceiling. For an owned,
        // SHA-256-verified fallback MKV missing EBML Info.Duration, fall back
        // to the verified receipt duration; render_proved_trim still proves
        // every selected video frame before publication.
        let total = Self::resolved_trim_source_duration_ms(
            actual_duration,
            owner.map(|(asset,_,_,_,_)| asset.duration_ms),
        ).ok_or_else(|| {
            tracing::warn!(codec = "stream-copy", start_ms = range.start_ms, end_ms = range.end_ms,
                "trim source duration unavailable");
            i18n::t!("Duration unknown")
        })?;
        let range = ClipTrimRangeMs::checked(range.start_ms as i64, range.end_ms as i64, total)
            .ok_or_else(|| {
                tracing::warn!(codec = "stream-copy", start_ms = range.start_ms, end_ms = range.end_ms,
                    source_duration_ms = total, "trim interval exceeds source");
                i18n::t!("Trim end exceeds source duration")
            })?;
        // This is the export worker's admission check, not capability
        // painting. Trim does not need Sway, an active game, or hardware encode.
        #[cfg(target_os = "linux")]
        let tools = recheck_clip_export_tools()?;
        #[cfg(not(target_os = "linux"))]
        let tools = RecordingTools::default();
        #[cfg(target_os = "linux")]
        let (ffmpeg, probe) = tools.paths()?;
        #[cfg(not(target_os = "linux"))]
        let (ffmpeg, _) = tools.paths().map_err(|_| i18n::t!("Clip export requires ffmpeg"))?;
        if !current() { return Err("Recording source authorization changed"); }
        let out_path = trimmed_output_path(root, &validated, range)?;
        #[cfg(target_os="linux")]
        if let Some((asset,job,permit,quota,published))=owner {
            const CHANGED: &str = "Recording source authorization changed";
            use std::io::{Seek,SeekFrom};
            if !current() || !permit.valid(){return Err(CHANGED);}
            let mut pinned=original.take().ok_or(CHANGED)?;
            pinned.seek(SeekFrom::Start(0)).map_err(|_|CHANGED)?;
            // /proc/self/fd/0 uses the verified original descriptor; the
            // gallery pathname is never reopened as an encoder input.
            let input = pinned.try_clone().map_err(|_|CHANGED)?;
            let used=saved_recording_usage(root).map_err(|e|recording_io_reason(e,"Recording quota unavailable"))?.saved_bytes;
            let proof=std::cell::Cell::new(None);
            let render=|mut output|{
                let stamp=render_proved_trim(ffmpeg,probe,&input,&mut output,range,&current,
                    &|bytes|quota.check(used,bytes).is_ok())?;
                proof.set(Some(stamp));
                Ok(())
            };
            return export_trim_with_publication(root,&validated,before,&out_path,render,|stage|{
                if !current() || !permit.valid(){return Err(CHANGED);}
                let (stamp,measured)=proof.get().ok_or("Trim frame evidence unavailable")?;
                let path=stage.path().to_owned();
                if !trim_asset_metadata_matches(stage.as_file(),stamp)||TrimSourceStamp::read(&path).ok()!=Some(stamp){
                    return Err("Verified trim candidate changed");
                }
                // Additional full-stream decode (including optional audio); the duration
                // recorded below comes from the already proved presentation interval.
                verified_video(ffmpeg,probe,&path).ok_or("Trim output could not be decoded")?;
                if digest_open_asset(&mut pinned,&validated,before,&current).ok().as_deref()!=Some(asset.sha256.as_str()) {
                    return Err(CHANGED);
                }
                let source_current=|| {
                    if TrimSourceStamp::read(&path).ok()!=Some(stamp){return Err("Verified trim candidate changed");}
                    if !current() || !trim_asset_metadata_matches(&pinned,before)
                        || read_published_asset(root,asset.scope.account,asset.job_id).as_ref()!=Some(asset)
                    {return Err(CHANGED);}
                    Ok(())
                };
                quota.publish(root,&path,stamp,&out_path,permit,source_current,||{
                    if !current() {return Err(CHANGED);}
                    let path=publish_trim_traced(stage,&validated,before,&out_path,Some(published))?;
                    persist_published_asset(root,&asset.scope,job,&path,measured).map_err(|_|"Trim asset index could not be committed; decoded file retained")?;
                    Ok(path)
                })
            });
        }
        let _=(owner,&current);
        #[cfg(all(test,target_os="linux"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let src=fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
                .open(&validated).map_err(|_|"Recording source unavailable")?;
            let render=|mut out|render_proved_trim(ffmpeg,probe,&src,&mut out,range,&current,&|_|true).map(|_|());
            export_trim_in(root,&validated,before,&out_path,render)
        }
        #[cfg(not(all(test,target_os="linux")))]
        { Err("Recording source authorization unavailable") }
    }
}

impl RecordingManager {
    fn shutdown_capture_and_saves(&mut self) {
        // Fence all owners before closing/joining any source. Keep a sealed
        // manual source for recovery; shutdown is not authority to publish it.
        self.revoke_capture();
        #[cfg(target_os = "linux")]
        let private = self.sealed_manual.as_ref().map(|s| s.directory.clone());
        self.clear_sealed_replay();
        #[cfg(not(target_os = "linux"))]
        self.revoke_save_permits();
        #[cfg(target_os = "linux")]
        let _ = preserve_capture_dir(private);
        self.stop_ring_capture();
        #[cfg(target_os = "linux")]
        {
            // Do not hold the child slot while joining the retired recorder.
            let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(mut child) = child { child.finish(); }
        }
        let _=preserve_capture_dir(self.capture_dir.take());
    }
}

impl Drop for RecordingManager {
    fn drop(&mut self) {
        self.shutdown_capture_and_saves();
    }
}

fn unique_clip_path(dir: &Path, prefix: &str, app_tag: u32, ts: u64) -> PathBuf {
    // Two pending jobs can reach this function before either publishes its
    // file. Reserve distinct process-local sequence names even in that case,
    // and avoid colliding with an existing fallback MKV sibling.
    loop {
        let seq = CLIP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!("{prefix}_{app_tag}_{ts}_{seq}.mp4"));
        if fs::symlink_metadata(&candidate).is_err()
            && fs::symlink_metadata(candidate.with_extension("mkv")).is_err()
        {
            return candidate;
        }
    }
}

#[cfg(test)]
fn record_async_save_outcome(async_save: &Mutex<AsyncSaveStatus>, result: Result<Option<PathBuf>, &'static str>) {
    record_async_save_receipt(async_save, next_recording_save_job(), None, None, result);
}

#[cfg(test)]
fn record_async_save_receipt(async_save:&Mutex<AsyncSaveStatus>,job_id:u64,requested_app_id:Option<u32>,expected_path:Option<PathBuf>,result:Result<Option<PathBuf>,&'static str>){
    record_scoped_save_receipt(async_save,job_id,requested_app_id,expected_path,None,result,None,None);
}
fn record_scoped_save_receipt(
    async_save: &Mutex<AsyncSaveStatus>,
    job_id: u64,
    requested_app_id: Option<u32>,
    expected_path: Option<PathBuf>,
    scope:Option<RecordingScope>,
    result: Result<Option<PathBuf>, &'static str>,
    duration_ms:Option<u64>, recovery_path:Option<PathBuf>,
) {
    let mut guard = async_save.lock().unwrap_or_else(|e| e.into_inner());
    if guard.completed.contains_key(&job_id){return;}
    // A terminal callback cannot consume another job's admission, even if
    // the game and output path happen to be identical. The true original
    // worker may finish later with its own exact session.
    match (guard.scoped_pending.get(&job_id), scope.as_ref()) {
        (Some(admitted), Some(actual)) if admitted == actual && actual.valid()
            && requested_app_id == Some(actual.app_id) && job_id != 0 => {}
        (None, None) => {} // historical unscoped fixture
        _ => return,
    }
    // A cancellation only wins before the existing publication claim, and a
    // managed save that never claimed publication can never be reported as OK.
    let managed = guard.save_permits.get(&job_id)
        .and_then(|permit| permit.4.as_ref()).cloned();
    let previous_phase = managed.as_ref().map(|control| control.finish_phase());
    let already_diagnosed = result.as_ref().err().is_some_and(|reason|
        recording_storage_fault(reason) || *reason == "Recording storage limit reached");
    let (result, duration_ms, recovery_path) = match (managed, previous_phase) {
        (Some(control), Some(SaveJobPhase::Cancelling)) => {
            // Accepted cancellation still owns the worker-exit fence when a
            // diagnosed storage failure is the more useful terminal result.
            guard.cancel_exits.insert(job_id, control);
            if already_diagnosed {
                (result, duration_ms, recovery_path)
            } else {
                let recovery = if result.is_err() { recovery_path } else { None };
                (Err(USER_CANCELLED), None, recovery)
            }
        }
        (Some(_), Some(phase)) if phase != SaveJobPhase::Publishing && matches!(result, Ok(Some(_))) => {
            (Err("Recording publication authorization revoked"), None, None)
        }
        _ => (result, duration_ms, recovery_path),
    };
    #[cfg(any(target_os="linux",test))]
    let replay = guard.replay_reads.get(&job_id);
    // The production worker already verifies the asset before reporting.
    // This final in-memory boundary also refuses a scoped success lacking a
    // measured duration, or a replay inconsistent with its frozen interval.
    let (result, duration_ms, recovery_path) = match result {
        Ok(Some(path)) if scope.is_some() => {
            let duration_ok = duration_ms.is_some_and(|ms| ms > 0);
            #[cfg(any(target_os="linux",test))]
            let bounded = replay.is_none_or(|read| duration_ms.is_some_and(|ms|
                replay_receipt_duration_valid(read.begin, read.end, ms))
                && expected_path.as_ref() == Some(&path));
            #[cfg(not(any(target_os="linux",test)))]
            let bounded = true;
            if duration_ok && bounded { (Ok(Some(path)), duration_ms, recovery_path) }
            else {
                // Admission selected a name, not a retained file. Only the
                // worker can provide independent evidence of a recovery path.
                (Err("Recording result duration disagrees with admitted interval"), None, recovery_path)
            }
        }
        Err(reason) => (Err(reason),None,recovery_path),
        Ok(None) => (Ok(None),None,recovery_path),
        result => (result, duration_ms, recovery_path),
    };
    guard.scoped_pending.remove(&job_id);guard.save_permits.remove(&job_id);
    #[cfg(any(target_os="linux",test))]
    guard.replay_reads.remove(&job_id);
    guard.in_flight = guard.in_flight.saturating_sub(1);
    match result {
        Ok(Some(path)) => {
            guard.last_completed_clip = Some(path.clone());
            // This job's one terminal receipt is a success; any outstanding error
            // belongs to a different export or capture. Its owner, not this
            // callback's arrival order, determines how it is acknowledged.
            let receipt=RecordingSaveReceipt {job_id,requested_app_id,expected_path,result:Ok(path),scope,duration_ms,recovery_path};
            guard.completed.insert(job_id,receipt.clone());guard.pending_delivery.push_back(receipt);
        }
        Ok(None) => {
            // An admitted job always has one terminal receipt; empty output is failure.
            let err="Recording produced no video data";guard.note_error(err, Some(job_id));
            let receipt=RecordingSaveReceipt{job_id,requested_app_id,expected_path,result:Err(err),scope,duration_ms:None,recovery_path};
            guard.completed.insert(job_id,receipt.clone());guard.pending_delivery.push_back(receipt);
        }
        Err(err) => {
            guard.note_error(err, Some(job_id));
            let receipt=RecordingSaveReceipt{job_id,requested_app_id,expected_path,result:Err(err),scope,duration_ms:None,recovery_path};
            guard.completed.insert(job_id,receipt.clone());guard.pending_delivery.push_back(receipt);
        }
    }
}

#[test]
fn m27u_unreported_worker_exit_consumes_only_its_exact_pending_job() {
    let scope=RecordingScope{account:1,app_id:2,session:3,output:"synthetic-output".into()};
    let ended=PublicationPermit::new().for_managed_save();
    let live=PublicationPermit::new().for_managed_save();
    let other=PublicationPermit::new().for_managed_save();
    let (send,wait)=std::sync::mpsc::channel();
    ended.4.as_ref().unwrap().attach_worker(std::thread::spawn(||{}));
    live.4.as_ref().unwrap().attach_worker(std::thread::spawn(move||{let _=wait.recv();}));
    let deadline=Instant::now()+Duration::from_secs(2);
    while !ended.4.as_ref().unwrap().worker_exited() && Instant::now()<deadline {
        std::thread::yield_now();
    }
    assert!(ended.4.as_ref().unwrap().worker_exited());
    let mut jobs=AsyncSaveStatus{in_flight:3,..Default::default()};
    for (id,permit) in [(11,ended),(12,live),(13,other)] {
        jobs.scoped_pending.insert(id,scope.clone());jobs.save_permits.insert(id,permit);
    }
    let jobs=Mutex::new(jobs);
    let retired=jobs.lock().unwrap().unreported_worker_exits();
    assert_eq!(retired,vec![(11,scope.clone())]);
    for (id,scope) in retired {
        record_scoped_save_receipt(&jobs,id,Some(scope.app_id),None,Some(scope),
            Err("Recording save not confirmed"),Some(99_999),None);
    }
    let state=jobs.lock().unwrap();
    assert_eq!(state.in_flight,2);
    assert_eq!(state.completed[&11].result,Err("Recording save not confirmed"));
    assert!(state.completed[&11].duration_ms.is_none() && state.completed[&11].recovery_path.is_none());
    assert_eq!(state.pending_delivery.len(),1);
    assert!(state.scoped_pending.contains_key(&12)&&state.scoped_pending.contains_key(&13));
    assert!(state.unreported_worker_exits().is_empty());
    drop(state);send.send(()).unwrap();
}

#[test]
fn w52_save_job_scope_and_original_worker_gate_cancel_terminal_fifo() {
    let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "DSI-1".into() };
    let foreign = RecordingScope { output: "HDMI-A-1".into(), ..scope.clone() };
    let first = PublicationPermit::new().for_managed_save();
    let other = PublicationPermit::new().for_managed_save();
    let mut status = AsyncSaveStatus { in_flight: 2, ..Default::default() };
    status.scoped_pending.insert(7, scope.clone());
    status.scoped_pending.insert(8, scope.clone());
    status.save_permits.insert(7, first.clone());
    status.save_permits.insert(8, other.clone());
    assert!(status.job_permit(&foreign, 7).is_none());
    assert!(status.job_permit(&scope, 0).is_none());
    assert!(status.job_permit(&scope, 9).is_none());
    let (done, barrier) = std::sync::mpsc::channel();
    first.4.as_ref().unwrap().attach_worker(std::thread::spawn(move || { let _=barrier.recv(); }));
    assert!(status.job_permit(&scope, 7).is_some_and(PublicationPermit::try_cancel_save_job));
    assert!(!first.valid());
    assert!(other.valid());
    assert_eq!(first.publish(|| Ok(1)), Err("Recording publication authorization revoked"));
    let state = Mutex::new(status);
    record_scoped_save_receipt(&state,7,Some(2),None,Some(foreign),Err("Recording produced no video data"),None,None);
    assert_eq!(state.lock().unwrap().in_flight, 2); // wrong output never retires job
    record_scoped_save_receipt(&state,7,Some(2),None,Some(scope.clone()),Err("Recording produced no video data"),None,None);
    {
        let status = state.lock().unwrap();
        assert_eq!(status.completed[&7].result, Err(USER_CANCELLED));
        assert!(!status.delivery_ready(7));
        assert!(status.job_permit(&scope, 8).is_some());
    }
    done.send(()).unwrap();
}

#[test]
fn m26a_manual_prelink_storage_failure_keeps_only_the_admitted_private_source() {
    let scope = RecordingScope { account: 7, app_id: 9, session: 11, output: "synthetic".into() };
    let source = PathBuf::from("synthetic-private-stage");
    let target = PathBuf::from("synthetic-proposed-output");
    for kind in [io::ErrorKind::StorageFull, io::ErrorKind::QuotaExceeded] {
        let p = PublicationPermit::new().for_managed_save();
        let reason = recording_io_reason(kind.into(), "Could not publish clip without overwriting media");
        let result: Result<(), _> = p.publish(|| Err(reason));
        assert_eq!(result, Err(reason));
        assert!(!p.valid());
        assert!(!p.preserve_manual_private_source("Recording publication source or destination changed"));
        let retained = p.preserve_manual_private_source(reason).then(|| source.clone());
        let mut jobs = AsyncSaveStatus { in_flight: 1, ..Default::default() };
        jobs.scoped_pending.insert(13, scope.clone());
        jobs.save_permits.insert(13, p.clone());
        let jobs = Mutex::new(jobs);
        record_scoped_save_receipt(&jobs, 13, Some(9), Some(target.clone()), Some(scope.clone()),
            Err(reason), None, retained);
        let jobs = jobs.lock().unwrap();
        let receipt = &jobs.completed[&13];
        assert_eq!(receipt.result, Err(reason));
        assert_eq!(receipt.recovery_path.as_ref(), Some(&source));
        assert_eq!(receipt.expected_path.as_ref(), Some(&target));
        assert_eq!(receipt.duration_ms, None);
        assert!(jobs.last_completed_clip.is_none() && jobs.scoped_pending.is_empty());
        assert_eq!(jobs.in_flight, 0);
        assert!(p.publish(|| Ok(())).is_err()); // no retry right on the old job

        let revoked = PublicationPermit::new().for_managed_save();
        assert_eq!(revoked.publish(|| Err::<(), _>(reason)), Err(reason));
        revoked.revoke();
        assert!(!revoked.preserve_manual_private_source(reason));
        let expired = PublicationPermit::through(Some(Instant::now())).for_managed_save();
        assert!(!expired.preserve_manual_private_source(reason));
    }
}

#[test]
fn w52_save_job_claim_and_real_storage_failure_never_become_cancelled() {
    let p = PublicationPermit::new().for_managed_save();
    let job = p.4.as_ref().unwrap();
    job.attach_worker(std::thread::spawn(|| {}));
    assert_eq!(p.publish(|| { assert!(!p.try_cancel_save_job()); Ok(123) }), Ok(123));
    assert_eq!(job.phase(), SaveJobPhase::Publishing);
    assert!(!p.try_cancel_save_job());
    assert!(p.publish(|| Ok(456)).is_err());
    assert!(!job.finish());

    let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "DSI-1".into() };
    for (job_id, reason) in [
        (9, RECORDING_VOLUME_FULL),
        (10, RECORDING_FILESYSTEM_QUOTA),
        (11, RECORDING_VOLUME_READ_ONLY),
        (12, RECORDING_VOLUME_MISSING),
        (13, RECORDING_VOLUME_PERMISSION_DENIED),
        (14, RECORDING_VOLUME_IO_ERROR),
    ] {
        let p = PublicationPermit::new().for_managed_save();
        p.4.as_ref().unwrap().attach_worker(std::thread::spawn(|| {}));
        assert!(p.try_cancel_save_job());
        let state = Mutex::new(AsyncSaveStatus { in_flight: 1, ..Default::default() });
        state.lock().unwrap().scoped_pending.insert(job_id, scope.clone());
        state.lock().unwrap().save_permits.insert(job_id, p);
        record_scoped_save_receipt(
            &state,
            job_id,
            Some(2),
            None,
            Some(scope.clone()),
            Err(reason),
            None,
            None,
        );
        assert_eq!(state.lock().unwrap().completed[&job_id].result, Err(reason));
    }
}


#[test]
fn m49c_cancelled_replay_counts_until_worker_exit_not_receipt_delivery() {
    use std::sync::mpsc;
    let scope = RecordingScope {
        account: 1, app_id: 2, session: 3, output: "synthetic".into(),
    };
    let ring = Arc::new(ReplayLedger::new(PathBuf::from("memory-only"), "fixture".into()));
    let make_read = |end| Arc::new(ReplayReadTicket {
        source: Arc::downgrade(&ring), begin: 0, end,
        pending_audio_generation: None, deadline: OnceLock::new(), seal: Mutex::new(None),
    });
    let first = PublicationPermit::new().for_managed_save();
    let second = PublicationPermit::new().for_managed_save();
    let third = PublicationPermit::new().for_managed_save();
    let worker = first.4.as_ref().unwrap();
    let (release, wait) = mpsc::channel::<()>();
    worker.attach_worker(std::thread::spawn(move || { let _ = wait.recv(); }));
    let read = make_read(6_000);
    let mut status = AsyncSaveStatus::default();
    for (job, read, permit) in [(11, make_read(5_000), first.clone()), (12, read.clone(), second.clone())] {
        assert_eq!(status.check_replay_admission(&scope, &read, &permit), Ok(()));
        status.in_flight += 1;
        status.scoped_pending.insert(job, scope.clone());
        status.replay_reads.insert(job, read);
        status.save_permits.insert(job, permit);
    }
    let status = Mutex::new(status);
    let third_read = make_read(7_000);
    let target = PathBuf::from("synthetic-proposed.mp4");
    let finish = |id, result, duration| record_scoped_save_receipt(
        &status, id, Some(scope.app_id), Some(target.clone()), Some(scope.clone()),
        result, duration, None,
    );
    assert!(first.try_cancel_save_job());
    assert!(!first.try_cancel_save_job());
    assert!(first.publish::<()>(|| panic!("cancelled publication")).is_err());
    finish(11, Err("native worker closed"), None);
    {
        let status = status.lock().unwrap();
        assert_eq!(status.in_flight, 1);
        assert_eq!(status.completed[&11].result, Err(USER_CANCELLED));
        assert!(status.last_completed_clip.is_none());
        assert!(!status.delivery_ready(11));
        assert_eq!(status.check_replay_admission(&scope, &read, &third), Err(REPLAY_SEGMENT_REQUESTED));
        let admission = status.check_replay_admission(&scope, &third_read, &third);
        assert_eq!(admission, Err("Replay save is busy"), "queued cancellation is not worker exit");
    }

    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !worker.worker_exited() {
        assert!(Instant::now() < deadline, "synthetic worker did not return");
        std::thread::yield_now();
    }
    {
        let status = status.lock().unwrap();
        assert!(status.delivery_ready(11));
        assert_eq!(status.pending_delivery.len(), 1);
        assert_eq!(status.check_replay_admission(&scope, &third_read, &third), Ok(()),
            "undelivered receipt alone must not consume capacity");
        assert_eq!(status.check_replay_admission(&scope, &read, &third), Err(REPLAY_SEGMENT_REQUESTED));
    }
    assert_eq!(second.publish(|| Ok(())), Ok(()));
    finish(12, Ok(Some(target.clone())), Some(6_000));
    finish(11, Ok(Some(target.clone())), Some(30_000)); // stale duplicate can't replace cancellation
    let status = status.lock().unwrap();
    assert_eq!(status.completed[&11].result, Err(USER_CANCELLED));
    assert_eq!(status.completed[&11].duration_ms, None);
    assert_eq!(status.completed[&12].result, Ok(target));
    assert_eq!(status.completed[&12].duration_ms, Some(6_000));
    assert_eq!(status.pending_delivery.iter().map(|receipt| receipt.job_id).collect::<Vec<_>>(), [11, 12]);
    assert!(status.scoped_pending.is_empty() && status.save_permits.is_empty() && status.replay_reads.is_empty());
    assert_eq!(status.in_flight, 0);
}

#[cfg(target_os="linux")]
fn published_asset_dir(root:&Path,create:bool)->io::Result<PathBuf>{
    use std::os::unix::fs::{DirBuilderExt,MetadataExt};
    if !root.is_absolute(){return Err(io::ErrorKind::InvalidInput.into());}
    for ancestor in root.ancestors(){
        let m=fs::symlink_metadata(ancestor)?;
        if !m.is_dir()||m.file_type().is_symlink(){return Err(io::ErrorKind::PermissionDenied.into());}
    }
    let index=root.join(".assets-v1");
    if create {
        match fs::DirBuilder::new().mode(0o700).create(&index){
            Ok(())=>{fs::File::open(root)?.sync_all()?;}
            Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},
            Err(e)=>return Err(e),
        }
    }
    let m=fs::symlink_metadata(&index)?;
    // SAFETY: no arguments; returns only the current process UID.
    if !m.is_dir()||m.file_type().is_symlink()||m.uid()!=unsafe{libc::geteuid()}||m.mode()&0o077!=0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(index)
}
#[cfg(target_os="linux")]
fn actual_container(path:&Path)->Option<RecordingAssetContainer>{
    let ext=path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("mp4"){Some(RecordingAssetContainer::Mp4)}
    else if ext.eq_ignore_ascii_case("mkv"){Some(RecordingAssetContainer::Matroska)}else{None}
}
#[cfg(target_os="linux")]
fn verified_asset_digest(path:&Path,stamp:TrimSourceStamp)->io::Result<String>{
    verified_asset_digest_while(path, stamp, &|| true)
}

#[cfg(target_os="linux")]
fn verified_asset_digest_while(path:&Path,stamp:TrimSourceStamp,current:&impl Fn()->bool)->io::Result<String>{
    use sha2::{Digest,Sha256};
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt,OpenOptionsExt};
    if !current() { return Err(io::ErrorKind::Interrupted.into()); }
    let mut file=fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(path)?;
    let m=file.metadata()?;
    // SAFETY: geteuid takes no arguments.
    if !m.is_file()||m.uid()!=unsafe{libc::geteuid()}||(m.dev(),m.ino(),m.ctime(),m.ctime_nsec())!=stamp.unix{
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes=[0u8;32*1024]; let mut length=0u64; let mut digest=Sha256::new();
    loop {
        if !current() { return Err(io::ErrorKind::Interrupted.into()); }
        let n=file.read(&mut bytes)?;
        if n==0{break;}
        length=length.saturating_add(n as u64);
        if length>stamp.len{return Err(io::ErrorKind::InvalidData.into());}
        digest.update(&bytes[..n]);
    }
    if !current() { return Err(io::ErrorKind::Interrupted.into()); }
    if length!=stamp.len||TrimSourceStamp::read(path).ok()!=Some(stamp){return Err(io::ErrorKind::InvalidData.into());}
    Ok(format!("{:x}",digest.finalize()))
}

/// Off-thread strict publication re-verification checking path, owner,
/// manifest permissions, file stamp, length, and chunked SHA-256 while
/// cooperating with `current()` so stale or timed-out checks abort promptly.
#[cfg(target_os = "linux")]
pub(crate) fn verify_published_asset_in(
    root: &Path,
    scope: &RecordingScope,
    job_id: u64,
    expected_path: &Path,
    expected_duration_ms: u64,
    current: &impl Fn() -> bool,
) -> Option<RecordingAssetReceipt> {
    if !current() || !scope.valid() || job_id == 0 || expected_duration_ms == 0 {
        return None;
    }
    let receipt = read_published_asset(root, scope.account, job_id)?;
    if &receipt.scope != scope
        || receipt.job_id != job_id
        || receipt.path != expected_path
        || receipt.duration_ms != expected_duration_ms
    {
        return None;
    }
    if verified_asset_digest_while(&receipt.path, receipt.stamp, current).ok().as_deref()
        != Some(receipt.sha256.as_str())
    {
        return None;
    }
    (current() && read_published_asset(root, scope.account, job_id).as_ref() == Some(&receipt))
        .then_some(receipt)
}
#[cfg(target_os="linux")]
fn trim_asset_metadata_matches(file:&fs::File, stamp:TrimSourceStamp)->bool {
    use std::os::unix::fs::MetadataExt;
    file.metadata().is_ok_and(|m| {
        // SAFETY: geteuid takes no arguments.
        m.is_file() && m.uid()==unsafe{libc::geteuid()} && m.mode()&0o022==0
            && m.len()==stamp.len && m.modified().ok()==Some(stamp.modified)
            && (m.dev(),m.ino(),m.ctime(),m.ctime_nsec())==stamp.unix
    })
}

#[cfg(target_os="linux")]
fn open_trim_asset(asset:&RecordingAssetReceipt)->io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file=fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(&asset.path)?;
    if !trim_asset_metadata_matches(&file,asset.stamp){return Err(io::ErrorKind::PermissionDenied.into());}
    Ok(file)
}

#[cfg(target_os="linux")]
fn digest_open_asset(file:&mut fs::File,path:&Path,stamp:TrimSourceStamp,current:&impl Fn()->bool)->io::Result<String>{
    use sha2::{Digest,Sha256};
    use std::io::{Read,Seek,SeekFrom};
    if !trim_asset_metadata_matches(file,stamp){return Err(io::ErrorKind::InvalidData.into());}
    file.seek(SeekFrom::Start(0))?;
    let mut bytes=[0u8;32*1024];
    let mut length=0u64;
    let mut digest=Sha256::new();
    loop {
        if !current(){return Err(io::ErrorKind::Interrupted.into());}
        let n=file.read(&mut bytes)?;
        if n==0{break;}
        length=length.saturating_add(n as u64);
        if length>stamp.len{return Err(io::ErrorKind::InvalidData.into());}
        digest.update(&bytes[..n]);
    }
    if length!=stamp.len||!trim_asset_metadata_matches(file,stamp)||TrimSourceStamp::read(path).ok()!=Some(stamp) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(format!("{:x}",digest.finalize()))
}

#[cfg(target_os="linux")]
fn persist_published_asset(root:&Path,scope:&RecordingScope,job_id:u64,path:&Path,ms:u64)
    ->io::Result<RecordingAssetReceipt>{
    persist_published_asset_stamped(root,scope,job_id,path,ms,None)
}

#[cfg(target_os="linux")]
fn persist_published_asset_stamped(root:&Path,scope:&RecordingScope,job_id:u64,path:&Path,ms:u64,
    expected:Option<TrimSourceStamp>)->io::Result<RecordingAssetReceipt>{
    use std::io::Write;
    if !scope.valid()||job_id==0||ms==0||path.parent()!=Some(root){
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let container=actual_container(path).ok_or(io::ErrorKind::InvalidData)?;
    let stamp=match expected {
        Some(linked)=>linked,
        None=>TrimSourceStamp::read(path).map_err(io::Error::other)?,
    };
    let sha256=verified_asset_digest(path,stamp)?;
    let receipt=RecordingAssetReceipt{scope:scope.clone(),job_id,path:path.to_owned(),duration_ms:ms,container,sha256,stamp};
    let dir=published_asset_dir(root,true)?;
    let mut tmp=tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(&mut tmp,&receipt).map_err(io::Error::other)?;
    tmp.flush()?;tmp.as_file().sync_all()?;
    tmp.persist_noclobber(dir.join(format!("{}-{job_id}.json",scope.account))).map_err(|e|e.error)?;
    fs::File::open(&dir)?.sync_all()?;
    read_published_asset(root,scope.account,job_id).filter(|loaded|loaded==&receipt)
        .ok_or_else(||io::Error::other("asset manifest readback failed"))
}
#[cfg(all(test, target_os = "linux"))]
pub(in crate::bigpicture) fn persist_fixture_recording_asset(
    root: &Path, scope: &RecordingScope, job: u64, path: &Path, duration: u64,
) -> io::Result<RecordingAssetReceipt> {
    persist_published_asset(root, scope, job, path, duration)
}

#[cfg(target_os="linux")]
fn read_published_asset(root:&Path,owner:u64,job_id:u64)->Option<RecordingAssetReceipt>{
    read_published_asset_with(root,owner,job_id,&|_|true)
}

#[cfg(target_os="linux")]
fn read_published_asset_with(root:&Path,owner:u64,job_id:u64,allowed:&impl Fn(&Path)->bool)->Option<RecordingAssetReceipt>{
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt,OpenOptionsExt};
    if owner==0||job_id==0{return None;}
    let dir=published_asset_dir(root,false).ok()?;
    let manifest=dir.join(format!("{owner}-{job_id}.json"));
    if !allowed(&manifest){return None;}
    let file=fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK)
        .open(manifest).ok()?;
    let m=file.metadata().ok()?;
    if !m.is_file()||m.uid()!=unsafe{libc::geteuid()}||m.mode()&0o077!=0||m.len()>16*1024{return None;}
    let mut bytes=Vec::new();file.take(16*1024+1).read_to_end(&mut bytes).ok()?;
    if bytes.len()>16*1024{return None;}
    let r:RecordingAssetReceipt=serde_json::from_slice(&bytes).ok()?;
    (r.scope.account==owner&&r.scope.valid()&&r.job_id==job_id&&r.path.parent()==Some(root)
        &&allowed(&r.path)&&actual_container(&r.path)==Some(r.container)&&r.duration_ms>0
        &&r.sha256.len()==64&&r.sha256.bytes().all(|b|b.is_ascii_hexdigit())
        &&TrimSourceStamp::read(&r.path).ok()==Some(r.stamp)).then_some(r)
}

#[cfg(target_os="linux")]
pub(crate) fn owned_recording_assets(root:&Path,owner:u64)->std::collections::BTreeMap<PathBuf,RecordingAssetReceipt>{
    collect_recording_assets(root,owner,||true)
}

#[cfg(target_os="linux")]
fn collect_recording_assets(root:&Path,owner:u64,current:impl Fn()->bool)->std::collections::BTreeMap<PathBuf,RecordingAssetReceipt>{
    let mut assets=std::collections::BTreeMap::new();
    let mut ambiguous=std::collections::BTreeSet::new();
    let Ok(dir)=published_asset_dir(root,false) else{return assets};
    let Ok(entries)=fs::read_dir(dir) else{return assets};
    let prefix=format!("{owner}-");
    for entry in entries.flatten(){
        if !current() { return Default::default(); }
        let name=entry.file_name();let Some(name)=name.to_str() else{continue};
        let Some(job)=name.strip_prefix(&prefix).and_then(|n|n.strip_suffix(".json")).and_then(|n|n.parse::<u64>().ok()) else{continue};
        if name!=format!("{owner}-{job}.json"){continue;}
        if let Some(asset)=read_published_asset(root,owner,job){
            let path=asset.path.clone();
            if assets.insert(path.clone(),asset).is_some(){ambiguous.insert(path);}
        }
    }
    for path in ambiguous{assets.remove(&path);}
    assets
}
// Storage's scoped read distinguishes an unreadable index from a complete
// empty index. It never reads another owner's receipt or another mount's asset.
/// Read-only Storage status. Never warm or initialize the recorder, take
/// ownership of a ring, extend its lifetime, or infer a usable review ticket.
#[cfg(target_os="linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StorageBackgroundReviewState { Busy, NoAuthorizedContent, Unavailable }

#[cfg(target_os="linux")]
fn storage_background_status(original_scope:bool, busy:Option<bool>)->StorageBackgroundReviewState {
    if !original_scope {return StorageBackgroundReviewState::NoAuthorizedContent;}
    match busy {
        Some(true)=>StorageBackgroundReviewState::Busy,
        Some(false)=>StorageBackgroundReviewState::NoAuthorizedContent,
        None=>StorageBackgroundReviewState::Unavailable,
    }
}

#[cfg(target_os="linux")]
pub(crate) fn storage_background_review_state(owner:u64)->StorageBackgroundReviewState {
    if owner==0{return StorageBackgroundReviewState::Unavailable;}
    let Some(global)=GLOBAL_MANAGER.get() else{return StorageBackgroundReviewState::NoAuthorizedContent;};
    let Ok(manager)=global.try_lock() else{return StorageBackgroundReviewState::Unavailable;};
    let live=manager.running_scope().filter(|scope|scope.account==owner
        && manager.effective_capture_mode()==RecordingMode::Background);
    let covered=manager.covered_replay_scope().filter(|scope|scope.account==owner);
    let Some(expected)=live.as_ref().or(covered) else{
        return StorageBackgroundReviewState::NoAuthorizedContent;
    };
    if manager.capture_scope.as_ref()==Some(expected)
        && (manager.background_armed || manager.ring.is_some() || manager.pending_ring.is_some()) {
        return StorageBackgroundReviewState::Busy;
    }
    if manager.ring_stopping.as_ref().is_some_and(|stopping|!stopping.is_retired()) {
        return StorageBackgroundReviewState::Busy;
    }
    let pending=manager.async_save.try_lock().ok().map(|status|
        status.replay_reads.keys().any(|job|status.scoped_pending.get(job)==Some(expected)));
    // Ordinary cover retains only the already-admitted pending replay job.
    // The actual stop path takes and drops the ring and its private TempDir;
    // even a remaining covered scope after that work completes is NOT an
    // independently sealed review inventory. No read-only lease is extended.
    storage_background_status(true,pending)
}

#[cfg(target_os="linux")]
pub(crate) fn storage_owned_recording_assets(
    root:&Path,owner:u64,current:impl Fn()->bool,allowed:impl Fn(&Path)->bool,
)->Result<std::collections::BTreeMap<PathBuf,RecordingAssetReceipt>,()> {
    if owner==0 || !current() {return Err(());}
    let dir=match published_asset_dir(root,false){
        Ok(dir)=>dir,
        Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Default::default()),
        Err(_)=>return Err(()),
    };
    if !allowed(&dir){return Err(());}
    let mut assets=std::collections::BTreeMap::new();
    let mut ambiguous=std::collections::BTreeSet::new();
    let prefix=format!("{owner}-");
    for entry in fs::read_dir(&dir).map_err(|_|())?{
        if !current(){return Err(());}
        let name=entry.map_err(|_|())?.file_name();
        let Some(name)=name.to_str() else{continue;};
        let Some(job)=name.strip_prefix(&prefix).and_then(|n|n.strip_suffix(".json")).and_then(|n|n.parse::<u64>().ok()) else{continue;};
        if name!=format!("{owner}-{job}.json"){continue;}
        if !allowed(&dir.join(name)){return Err(());}
        if let Some(asset)=read_published_asset_with(root,owner,job,&allowed){
            let path=asset.path.clone();
            if assets.insert(path.clone(),asset).is_some(){ambiguous.insert(path);}
        }
    }
    if !current() || !allowed(&dir){return Err(());}
    for path in ambiguous{assets.remove(&path);}
    Ok(assets)
}


// M35J: independent metadata receipt; never an asset/action grant.
#[cfg(target_os="linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum PersonalPublishedCount {
    Unavailable, Partial, Failed, Complete(usize),
}

#[cfg(target_os="linux")]
fn personal_index_version(meta: &fs::Metadata) -> Option<(u64,u64,u64,i64,i64,i64,i64)> {
    use std::os::unix::fs::MetadataExt;
    (meta.ino()!=0 && (meta.ctime(),meta.ctime_nsec())!=(0,0)
        && (0..1_000_000_000).contains(&meta.ctime_nsec()))
        .then_some((meta.dev(),meta.ino(),meta.len(),meta.mtime(),meta.mtime_nsec(),meta.ctime(),meta.ctime_nsec()))
}

/// Only the already-admitted ordinary per-game gallery calls this read-only
/// helper. A present and stable private publication index is required, even
/// for zero. Never open a clip or consult its contents, duration/probe, live
/// ring, presentation album, or filenames for ownership. No index creation.
#[cfg(target_os="linux")]
pub(in crate::bigpicture) fn personal_published_index_count(
    root:&Path, owner:u64, app:u32, current:&impl Fn()->bool,
) -> PersonalPublishedCount {
    use PersonalPublishedCount::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt,OpenOptionsExt};
    const LIMIT:usize=4096;
    if owner==0 || app==0 || !current() {return Unavailable;}
    let dir=match published_asset_dir(root,false) {
        Ok(dir)=>dir,
        Err(e) if e.kind()==io::ErrorKind::NotFound=>return Unavailable,
        Err(_)=>return Failed,
    };
    let Ok(held)=fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY|libc::O_NOFOLLOW).open(&dir) else{return Failed;};
    let Some(before)=held.metadata().ok().as_ref().and_then(personal_index_version) else{return Partial;};
    let root_version=||fs::symlink_metadata(root).ok().filter(|m|m.is_dir()&&!m.file_type().is_symlink())
        .as_ref().and_then(personal_index_version);
    let Some(root_before)=root_version() else{return Partial;};
    let bound=||current() && root_version()==Some(root_before)
        && published_asset_dir(root,false).ok().as_ref()==Some(&dir)
        && held.metadata().ok().as_ref().and_then(personal_index_version)==Some(before)
        && fs::symlink_metadata(&dir).ok().filter(|m|m.is_dir()&&!m.file_type().is_symlink())
            .as_ref().and_then(personal_index_version)==Some(before);
    if !bound(){return Partial;}
    let anchor=PathBuf::from(format!("/proc/self/fd/{}",held.as_raw_fd()));
    let Ok(entries)=fs::read_dir(&anchor) else{return Failed;};
    let prefix=format!("{owner}-");
    let mut paths=std::collections::BTreeSet::new();
    let mut identities=std::collections::BTreeSet::new();
    let mut receipts=Vec::new();
    for (n,entry) in entries.enumerate(){
        if !current(){return Unavailable;}
        if n>=LIMIT{return Partial;}
        let Ok(entry)=entry else{return Partial;};
        let name=entry.file_name();
        let Some(name)=name.to_str() else {return Partial;};
        if !name.starts_with(&prefix){continue;}
        let Some(job)=name.strip_prefix(&prefix).and_then(|s|s.strip_suffix(".json"))
            .and_then(|s|s.parse::<u64>().ok()).filter(|&job|job!=0&&name==format!("{owner}-{job}.json"))
            else{return Partial;};
        let path=anchor.join(name);
        let Ok(file)=fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(&path) else{return Partial;};
        let Some((asset,manifest_version))=parse_published_asset_manifest(file,root,owner,job)
            else{return Partial;};
        let stamp=asset.stamp;
        if stamp.unix.1==0 || (stamp.unix.2,stamp.unix.3)==(0,0)
            || !(0..1_000_000_000).contains(&stamp.unix.3)
            || !paths.insert(asset.path.clone()) || !identities.insert((stamp.unix.0,stamp.unix.1)) {
            return Partial;
        }
        // Other apps' manifests are already in the admitted owner's index.
        // Do not inspect their media paths for the current app's count.
        if asset.scope.app_id==app && (!current() || TrimSourceStamp::read(&asset.path).ok()!=Some(stamp)){
            return Partial;
        }
        receipts.push((path,manifest_version,asset));
    }
    if !bound(){return Partial;}
    let mut count=0;
    for (path,version,asset) in receipts {
        if !current(){return Unavailable;}
        let Ok(meta)=fs::symlink_metadata(path) else{return Partial;};
        if !meta.is_file() || meta.file_type().is_symlink()
            || meta.uid()!=unsafe{libc::geteuid()} || meta.mode()&0o077!=0
            || (meta.dev(),meta.ino(),meta.len(),meta.ctime(),meta.ctime_nsec())!=version {
            return Partial;
        }
        if asset.scope.app_id==app {
            if !current() || TrimSourceStamp::read(&asset.path).ok()!=Some(asset.stamp){return Partial;}
            count+=1;
        }
    }
    if bound(){Complete(count)}else{Partial}
}

// Synthetic metadata fixtures only; never reachable from a production path.
#[cfg(all(test,target_os="linux"))]
pub(in crate::bigpicture) fn personal_index_fixture_manifest(root:&Path,owner:u64,app:u32,job:u64,path:&Path){
    use std::os::unix::fs::OpenOptionsExt;
    let index=published_asset_dir(root,true).unwrap();
    let receipt=RecordingAssetReceipt{
        scope:RecordingScope {account:owner,app_id:app,session:1,output:"synthetic".to_owned()},
        job_id:job,path:path.to_owned(),duration_ms:1,container:actual_container(path).unwrap(),
        sha256:"0".repeat(64),stamp:TrimSourceStamp::read(path).unwrap(),
    };
    let file=fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(index.join(format!("{owner}-{job}.json"))).unwrap();
    serde_json::to_writer(file,&receipt).unwrap();
}

#[cfg(all(test,target_os="linux"))]
#[test]
fn w53_m35j_published_index_requires_complete_unique_stable_manifests(){
    use PersonalPublishedCount::*;
    let temp=tempfile::tempdir().unwrap();
    let root=temp.path();
    let current=||true;
    assert_eq!(personal_published_index_count(root,7,42,&current),Unavailable);
    let index=published_asset_dir(root,true).unwrap();
    assert_eq!(personal_published_index_count(root,7,42,&current),Complete(0));
    let a=root.join("synthetic-a.mp4");let b=root.join("synthetic-b.mkv");
    // These are deliberately not media bodies; we exercise only stat and
    // the isolated synthetic manifest format, never decode/digest/playback.
    fs::write(&a,b"metadata fixture").unwrap();fs::write(&b,b"metadata fixture").unwrap();
    personal_index_fixture_manifest(root,7,42,1,&a);
    personal_index_fixture_manifest(root,7,42,2,&b);
    assert_eq!(personal_published_index_count(root,7,42,&current),Complete(2));
    assert_eq!(personal_published_index_count(root,7,43,&current),Complete(0));
    assert_eq!(personal_published_index_count(root,7,42,&||false),Unavailable);
    let manifest=index.join("7-1.json");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&manifest,fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(personal_published_index_count(root,7,42,&current),Partial);
    fs::set_permissions(&manifest,fs::Permissions::from_mode(0o600)).unwrap();
    // Same named media after publication no longer matches its exact stamp.
    fs::write(&a,b"same pathname replacement different version").unwrap();
    assert_eq!(personal_published_index_count(root,7,42,&current),Partial);
    let duplicate=tempfile::tempdir().unwrap();
    let path=duplicate.path().join("synthetic.mp4");
    fs::write(&path,b"fixture").unwrap();
    personal_index_fixture_manifest(duplicate.path(),7,42,1,&path);
    personal_index_fixture_manifest(duplicate.path(),7,42,2,&path);
    assert_eq!(personal_published_index_count(duplicate.path(),7,42,&current),Partial);
    let corrupt=tempfile::tempdir().unwrap();
    let index=published_asset_dir(corrupt.path(),true).unwrap();
    use std::os::unix::fs::OpenOptionsExt;
    use std::io::Write;
    let mut bad=fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(index.join("7-9.json")).unwrap();
    bad.write_all(b"not a receipt").unwrap();
    drop(bad);
    assert_eq!(personal_published_index_count(corrupt.path(),7,42,&current),Partial);
}

#[cfg(target_os = "linux")]
fn parse_published_asset_manifest(
    file: fs::File,
    root: &Path,
    owner: u64,
    job_id: u64,
) -> Option<(RecordingAssetReceipt, (u64, u64, u64, i64, i64))> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().ok()?;
    // SAFETY: geteuid takes no arguments and returns only the current process UID.
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || m.len() > 16 * 1024
    {
        return None;
    }
    let witness = (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 16 * 1024 {
        return None;
    }
    let r: RecordingAssetReceipt = serde_json::from_slice(&bytes).ok()?;
    (r.scope.account == owner
        && r.scope.valid()
        && r.job_id == job_id
        && r.path.parent() == Some(root)
        && actual_container(&r.path) == Some(r.container)
        && r.duration_ms > 0
        && r.sha256.len() == 64
        && r.sha256.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some((r, witness))
}

/// Retire matching `{owner}-{job}.json` receipts after the exact recording file
/// has been removed. Never creates `.assets-v1`, never opens another owner's
/// receipt, and never removes a receipt whose target file is still live with
/// `deleted_stamp`.
#[cfg(target_os = "linux")]
pub(crate) fn retire_published_asset(
    root: &Path,
    owner: u64,
    path: &Path,
    deleted_stamp: TrimSourceStamp,
) -> io::Result<usize> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    if owner == 0 {
        return Ok(0);
    }
    if !root.is_absolute()
        || root
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if path.parent() != Some(root)
        || path.file_name().is_none()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || actual_container(path).is_none()
    {
        return Ok(0);
    }
    // Never retire while the exact recording file is still live on disk.
    if TrimSourceStamp::read(path).ok() == Some(deleted_stamp) {
        return Ok(0);
    }
    let dir = match published_asset_dir(root, false) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let named_dir = fs::symlink_metadata(&dir)?;
    let dir_fd = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&dir)?;
    let opened_dir = dir_fd.metadata()?;
    // SAFETY: geteuid takes no arguments and returns only the current process UID.
    let euid = unsafe { libc::geteuid() };
    if !opened_dir.is_dir()
        || opened_dir.uid() != euid
        || opened_dir.mode() & 0o077 != 0
        || (opened_dir.dev(), opened_dir.ino()) != (named_dir.dev(), named_dir.ino())
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }

    let dir_still_bound = || {
        published_asset_dir(root, false).ok().is_some_and(|cur| {
            cur == dir
                && fs::symlink_metadata(&cur).ok().is_some_and(|m| {
                    m.is_dir()
                        && !m.file_type().is_symlink()
                        && m.uid() == euid
                        && m.mode() & 0o077 == 0
                        && (m.dev(), m.ino()) == (opened_dir.dev(), opened_dir.ino())
                })
        })
    };

    let prefix = format!("{owner}-");
    let proc_dir = PathBuf::from(format!("/proc/self/fd/{}", dir_fd.as_raw_fd()));
    let mut candidates = Vec::new();
    for entry in fs::read_dir(&proc_dir)? {
        if !dir_still_bound() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let Ok(entry) = entry else { continue; };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue; };
        let Some(job) = name
            .strip_prefix(&prefix)
            .and_then(|n| n.strip_suffix(".json"))
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|&job| job > 0)
        else {
            continue;
        };
        if name != format!("{owner}-{job}.json") {
            continue;
        }
        candidates.push((name.to_owned(), job));
    }

    let mut retired = 0usize;
    for (name, job) in candidates {
        if !dir_still_bound() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let Ok(c_name) = CString::new(name.as_str()) else { continue; };
        // SAFETY: `dir_fd` is our validated `.assets-v1` directory fd and `c_name`
        // is a single NUL-terminated ASCII filename component.
        let fd_raw = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd_raw < 0 {
            continue;
        }
        // SAFETY: `openat` returned a newly opened unique file descriptor.
        let file = unsafe { fs::File::from_raw_fd(fd_raw) };
        let Some((receipt, witness)) = parse_published_asset_manifest(file, root, owner, job) else {
            continue;
        };
        if receipt.path != path || receipt.stamp != deleted_stamp {
            continue;
        }
        if TrimSourceStamp::read(path).ok() == Some(deleted_stamp) || !dir_still_bound() {
            continue;
        }
        let anchored = proc_dir.join(&name);
        let Ok(now_meta) = fs::symlink_metadata(&anchored) else { continue; };
        if now_meta.file_type().is_symlink()
            || !now_meta.is_file()
            || now_meta.uid() != euid
            || now_meta.mode() & 0o077 != 0
            || (
                now_meta.dev(),
                now_meta.ino(),
                now_meta.len(),
                now_meta.ctime(),
                now_meta.ctime_nsec(),
            ) != witness
        {
            continue;
        }
        // SAFETY: `dir_fd` is our validated `.assets-v1` directory fd and `c_name`
        // is a single regular-file component just verified to match `witness`.
        if unsafe { libc::unlinkat(dir_fd.as_raw_fd(), c_name.as_ptr(), 0) } == 0 {
            retired += 1;
        }
    }
    if retired > 0 {
        let _ = dir_fd.sync_all();
    }
    Ok(retired)
}

#[cfg(target_os="linux")]
pub(crate) fn owned_recording_stamp_current(asset:&RecordingAssetReceipt)->bool{
    TrimSourceStamp::read(&asset.path).ok()==Some(asset.stamp)
}
#[cfg(target_os = "linux")]
pub(crate) fn owned_recording_file_current(asset: &RecordingAssetReceipt, file: &fs::File) -> bool {
    trim_asset_metadata_matches(file, asset.stamp) && owned_recording_stamp_current(asset)
}
#[cfg(target_os="linux")]
pub(crate) fn owned_recording_asset(root:&Path,owner:u64,path:&Path)->Option<RecordingAssetReceipt>{
    let asset=owned_recording_assets(root,owner).remove(path)?;
    (verified_asset_digest(path,asset.stamp).ok().as_deref()==Some(asset.sha256.as_str())).then_some(asset)
}
#[cfg(target_os="linux")]
pub(crate) fn trim_source_receipt(root:&Path,owner:u64,path:&Path,expected:TrimSourceStamp,
    cancelled:&AtomicBool,permit:&PublicationPermit)->Option<RecordingAssetReceipt>{
    let current=||!cancelled.load(Ordering::Acquire)&&permit.not_expired();
    if !current(){return None;}
    let asset=collect_recording_assets(root,owner,current).remove(path)?;
    (current()&&asset.stamp==expected).then_some(asset)
}

#[cfg(target_os = "linux")]
pub(crate) fn checked_recording_publication(
    root: &Path, expected: &RecordingScope, job: u64, path: &Path, current: impl Fn() -> bool,
) -> Option<RecordingAssetReceipt> {
    if !current() { return None; }
    let asset = read_published_asset(root, expected.account, job)?;
    if &asset.scope != expected || asset.path != path { return None; }
    let mut file = open_trim_asset(&asset).ok()?;
    let digest = digest_open_asset(&mut file, path, asset.stamp, &current).ok()?;
    (digest == asset.sha256
        && read_published_asset(root, expected.account, job).as_ref() == Some(&asset)
        && current()).then_some(asset)
}

#[cfg(target_os="linux")]
pub(crate) fn checked_trim_publication(root:&Path,expected:&RecordingScope,job:u64,path:&Path,cancelled:&AtomicBool)
    ->Option<RecordingAssetReceipt>{
    checked_recording_publication(root, expected, job, path, || !cancelled.load(Ordering::Acquire))
}

#[cfg(target_os="linux")]
pub(crate) fn new_trim_publication_permit()->PublicationPermit{
    PublicationPermit::through(Some(Instant::now()+Duration::from_secs(120)))
}

#[cfg(target_os="linux")]
pub(crate) fn new_trim_job()->u64{next_recording_save_job()}
fn is_valid_non_empty_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
}

// A failed admitted output must not let TempDir's normal cleanup erase the
// sole finalized recording. The private directory remains unindexed.
fn preserve_capture_dir(lease:Option<Arc<tempfile::TempDir>>)->Option<PathBuf>{
    let lease=lease?;
    let path=lease.path().to_owned();
    if fs::read_dir(&path).is_ok_and(|mut entries|entries.next().is_none()){return None;}
    match Arc::try_unwrap(lease){
        Ok(lease)=>{let _=lease.keep();}
        Err(shared)=>{std::mem::forget(shared);} // pin source on failure even with a concurrent reader
    }
    Some(path)
}

#[cfg(target_os="linux")]
fn bounded_media_output_while(cmd:&mut std::process::Command, timeout:Duration,current:&impl Fn()->bool)->Option<String>{
    bounded_media_output_with_input(cmd,timeout,current,std::process::Stdio::null(),1024*1024)
}
#[cfg(target_os="linux")]
fn bounded_media_output_with_input(cmd:&mut std::process::Command,timeout:Duration,current:&impl Fn()->bool,
    input:std::process::Stdio, max_output:u64)->Option<String>{
    use std::io::{Read,Seek,SeekFrom};
    use std::process::Stdio;
    if !current(){return None;}
    let until=Instant::now().checked_add(timeout)?;
    let mut file=tempfile::tempfile().ok()?;
    let mut child=cmd.stdin(input).stderr(Stdio::null()).stdout(file.try_clone().ok()?).spawn().ok()?;
    let ok=loop{
        if !current()||Instant::now()>=until||!file.metadata().is_ok_and(|m|m.len()<=max_output){
            terminate_and_reap(&mut child);break false;
        }
        match child.try_wait(){
            Ok(Some(status))=>break status.success(),
            Ok(None)=>std::thread::sleep(Duration::from_millis(20)),
            Err(e) if e.kind()==io::ErrorKind::Interrupted=>continue,
            _=>{terminate_and_reap(&mut child);break false;}
        }
    };
    if !ok||!current()||file.metadata().ok()?.len()>max_output{return None;}
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut text=String::new();file.take(max_output+1).read_to_string(&mut text).ok()?;
    (current()&&text.len() as u64<=max_output).then_some(text)
}
/// Only this sole-output replay encoder may publish an exhausted destination
/// category; probing/trim/remux and their existing bounded output stay unchanged.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplayEncodeFailure { DestinationFull, DestinationQuota, Revoked, Timeout, Unknown }

#[cfg(target_os = "linux")]
impl ReplayEncodeFailure {
    fn reason(self) -> &'static str {
        match self {
            Self::DestinationFull => RECORDING_VOLUME_FULL,
            Self::DestinationQuota => RECORDING_FILESYSTEM_QUOTA,
            Self::Revoked => "Recording publication authorization revoked",
            Self::Timeout | Self::Unknown => "Failed to export actual replay interval",
        }
    }
}

/// FFmpeg's own indexed output-muxer log context for the sole MP4 output,
/// not a substring on arbitrary stderr, an input, an encoder, or stdout.
/// Unknown versions/localized/partial/conflicting diagnostics stay unknown.
/// These fixed messages describe actual output packet/trailer/close writes.
#[cfg(target_os = "linux")]
fn replay_output_write_fault(diagnostic: &[u8]) -> Option<ReplayEncodeFailure> {
    use ReplayEncodeFailure as Fail;
    if !diagnostic.ends_with(b"\n") { return None; }
    let diagnostic = std::str::from_utf8(diagnostic).ok()?;
    let mut found = None;
    let mut mux_write = None;
    for line in diagnostic.lines() {
        let Some((address,message)) = line.strip_prefix("[out#0/mp4 @ 0x")
            .and_then(|tail| tail.split_once("] ")) else { continue; };
        if address.is_empty() || !address.bytes().all(|b| b.is_ascii_hexdigit()) { continue; }
        if message == "Error muxing a packet" {
            // Some FFmpeg builds put the AVERROR on a separate task line.
            // Only accept it after that exact write event, on the same output context.
            mux_write = Some(address);
            continue;
        }
        let failure = if let Some(error) = ["Error muxing a packet: ", "Error writing trailer: ", "Error closing file: "]
            .into_iter().find_map(|prefix| message.strip_prefix(prefix)) {
            match error {
                "No space left on device" => Fail::DestinationFull,
                "Disk quota exceeded" => Fail::DestinationQuota,
                _ => continue,
            }
        } else if mux_write == Some(address) {
            let Some((code, description)) = message.strip_prefix("Task finished with error code: ")
                .and_then(|tail| tail.split_once(" (")) else { continue; };
            let code = code.parse::<i32>().ok();
            mux_write = None;
            match (code,description) {
                (Some(code),"No space left on device)") if code == -libc::ENOSPC => Fail::DestinationFull,
                (Some(code),"Disk quota exceeded)") if code == -libc::EDQUOT => Fail::DestinationQuota,
                _ => continue,
            }
        } else { continue; };
        if found.is_some_and(|old| old != failure) { return None; }
        found = Some(failure);
    }
    found
}

#[cfg(target_os = "linux")]
fn drain_replay_diagnostic(reader: &mut std::process::ChildStderr, received: &mut Vec<u8>) -> io::Result<bool> {
    use std::io::Read;
    const LIMIT: usize = 64 * 1024;
    let mut chunk = [0; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(true),
            Ok(n) if received.len() + n <= LIMIT => received.extend_from_slice(&chunk[..n]),
            Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => return Ok(false),
            Err(e) => return Err(e),
        }
    }
}

/// Own the final/private output argument here so out#0/mp4 is tied to the
/// one staging destination constructed by export_live_tail. Keep the old
/// stdout temporary output bound; its creation, I/O, and bytes are never
/// destination evidence. Collect diagnostic bytes only in bounded memory.
#[cfg(target_os = "linux")]
fn bounded_replay_encode(
    cmd: &mut std::process::Command, work: &Path, timeout: Duration, current: &impl Fn() -> bool,
    stdout_file: impl FnOnce() -> io::Result<fs::File>,
) -> Result<(), ReplayEncodeFailure> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::fd::AsRawFd;
    use std::process::Stdio;
    use ReplayEncodeFailure as Fail;
    if !current() { return Err(Fail::Revoked); }
    let until = Instant::now().checked_add(timeout).ok_or(Fail::Unknown)?;
    let stage = work.join("tail.mp4");
    if !work.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with(".replay-"))
        || !fs::symlink_metadata(work).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
        || !matches!(fs::symlink_metadata(&stage), Err(e) if e.kind()==io::ErrorKind::NotFound)
    { return Err(Fail::Unknown); }
    let mut file = stdout_file().map_err(|_| Fail::Unknown)?;
    let stdout = file.try_clone().map_err(|_| Fail::Unknown)?;
    if !current() { return Err(Fail::Revoked); }
    if Instant::now() >= until { return Err(Fail::Timeout); }
    let mut child = cmd.arg(&stage).env("LC_ALL","C").env_remove("AV_LOG_FORCE_COLOR")
        .env("AV_LOG_FORCE_NOCOLOR","1").stdin(Stdio::null()).stdout(stdout)
        .stderr(Stdio::piped()).spawn().map_err(|_| Fail::Unknown)?;
    let Some(mut stderr) = child.stderr.take() else {
        terminate_and_reap(&mut child);
        return Err(Fail::Unknown);
    };
    let fd = stderr.as_raw_fd();
    // SAFETY: the owned ChildStderr keeps fd open; change only its own
    // nonblocking status to honor the common worker deadline and revocation.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        terminate_and_reap(&mut child);
        return Err(Fail::Unknown);
    }
    const MAX_STDOUT: u64 = 1024 * 1024;
    let mut diagnostic = Vec::new();
    let status = loop {
        let stop = if !current() { Some(Fail::Revoked) }
            else if Instant::now() >= until { Some(Fail::Timeout) }
            else if !file.metadata().is_ok_and(|m| m.len() <= MAX_STDOUT)
                || drain_replay_diagnostic(&mut stderr, &mut diagnostic).is_err() { Some(Fail::Unknown) }
            else { None };
        if let Some(failure) = stop {
            terminate_and_reap(&mut child);
            return Err(failure);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status, // already reaped
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) if e.kind()==io::ErrorKind::Interrupted => continue,
            Err(_) => { terminate_and_reap(&mut child); return Err(Fail::Unknown); }
        }
    };
    if !current() { return Err(Fail::Revoked); }
    if Instant::now() >= until { return Err(Fail::Timeout); }
    // EOF is essential: never classify truncated/unreadable output or wait
    // for a stray descendant holding the pipe. No path or diagnostic escapes.
    if drain_replay_diagnostic(&mut stderr, &mut diagnostic).ok()!=Some(true) {
        return Err(Fail::Unknown);
    }
    let bytes = file.metadata().map_err(|_| Fail::Unknown)?.len();
    if bytes > MAX_STDOUT { return Err(Fail::Unknown); }
    if !status.success() {
        // A real private regular file must have been opened by this output;
        // a source failure or failed stdout/temp operation is not proof.
        let fault = if status.code().is_some() && bytes==0 && fs::symlink_metadata(&stage)
            .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink()) {
            replay_output_write_fault(&diagnostic).unwrap_or(Fail::Unknown)
        } else { Fail::Unknown };
        return Err(if !current() { Fail::Revoked } else if Instant::now()>=until { Fail::Timeout } else { fault });
    }
    file.seek(SeekFrom::Start(0)).map_err(|_| Fail::Unknown)?;
    let mut text = String::new();
    file.take(MAX_STDOUT+1).read_to_string(&mut text).map_err(|_| Fail::Unknown)?;
    if !current() { return Err(Fail::Revoked); }
    if Instant::now()>=until { return Err(Fail::Timeout); }
    if text.len() as u64 > MAX_STDOUT { return Err(Fail::Unknown); }
    Ok(())
}
#[cfg(target_os="linux")]
fn measured_container_duration_while(probe:&Path,path:&Path,current:&impl Fn()->bool)->Option<u64>{
    let text=bounded_media_output_while(media_command(probe).args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-show_entries","format=duration","-of","default=noprint_wrappers=1:nokey=1","-i"]).arg(path),Duration::from_secs(8),current)?;
    let secs=text.trim().parse::<f64>().ok()?;
    (secs.is_finite()&&secs>0.0&&secs<=f64::from(u32::MAX)).then(||(secs*1000.0).round() as u64).filter(|v|*v>0)
}
// These workers only publish one explicitly authorized game track or no
// audio. Use a mandatory map so a lost track cannot silently become a
// video-only output, and never map unexpected audio for video-only capture.
#[cfg(any(target_os = "linux", test))]
fn scoped_clip_audio_map(expected: bool) -> &'static [&'static str] {
    if expected { &["-map", "0:a:0"] } else { &["-an"] }
}

#[cfg(target_os="linux")]
fn encoded_game_audio(probe:&Path,path:&Path,current:&impl Fn()->bool)->Option<bool>{
    observed_game_audio(probe,path,current)?.layout
}
#[cfg(any(target_os="linux",test))]
struct GameAudioObservation { tracks: usize, layout: Option<bool> }
#[cfg(target_os="linux")]
fn observed_game_audio(probe:&Path,path:&Path,current:&impl Fn()->bool)->Option<GameAudioObservation>{
    let text=bounded_media_output_while(media_command(probe).args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-select_streams","a","-show_entries","stream=codec_name,channels,sample_rate",
        "-of","json","-i"]).arg(path),Duration::from_secs(8),current)?;
    observe_game_audio_layout(&text)
}
#[cfg(any(target_os="linux",test))]
fn game_audio_layout(text:&str)->Option<bool>{ observe_game_audio_layout(text)?.layout }
#[cfg(any(target_os="linux",test))]
fn observe_game_audio_layout(text:&str)->Option<GameAudioObservation>{
    let json:serde_json::Value=serde_json::from_str(text).ok()?;
    let streams=json.get("streams")?.as_array()?;
    // Only count identifiable audio streams from the bounded, audio-only probe.
    if !streams.iter().all(|s| s.get("codec_name").and_then(|n| n.as_str()).is_some_and(|n| !n.is_empty())) {
        return None;
    }
    let layout=match streams.as_slice(){
        []=>Some(false),
        [one] if one.get("codec_name")?.as_str()==Some("aac")
            &&one.get("channels")?.as_u64()==Some(2)&&one.get("sample_rate")?.as_str()==Some("48000")=>Some(true),
        _=>None,
    };
    Some(GameAudioObservation { tracks: streams.len(), layout })
}
#[cfg(target_os="linux")]
fn verified_video(ffmpeg:&Path,probe:&Path,path:&Path)->Option<u64>{
    verify_video_decode(ffmpeg,probe,path,&||true,false).map(|(ms,_)|ms)
}
#[cfg(target_os="linux")]
fn verify_video_decode(ffmpeg:&Path,probe:&Path,path:&Path,current:&impl Fn()->bool,exact_frames:bool)
    ->Option<(u64,u64)>
{
    if !current()||!is_valid_non_empty_file(path){return None;}
    let stamp=TrimSourceStamp::read(path).ok()?;
    let ms=measured_container_duration_while(probe,path,current)?;
    let timeout=Duration::from_secs((ms/1000).saturating_mul(2).clamp(30,240));
    let mut cmd=media_command(ffmpeg);
    cmd.args(["-nostdin","-v","error","-xerror","-protocol_whitelist","file","-format_whitelist",TRIM_FORMATS]);
    if exact_frames { cmd.args(["-err_detect","explode"]); }
    cmd.arg("-i").arg(path).args(["-map","0:v:0","-map","0:a:0?","-abort_on","empty_output+empty_output_stream"]);
    // The null verification output must not duplicate/drop frames to reach a
    // nominal cadence. Compare the terminal count against replay MP4 samples
    // or complete native writes and their manual remux.
    if exact_frames { cmd.args(["-fps_mode","passthrough"]); }
    cmd.args(["-progress","pipe:1","-f","null","-"]);
    let text=bounded_media_output_while(&mut cmd,timeout,current)?;
    let frames=if exact_frames {
        replay_terminal_decoded_frames(&text)?
    } else {
        text.lines().filter_map(|s|s.strip_prefix("frame=")?.trim().parse::<u64>().ok()).max()?
    };
    (frames>0 && current() && TrimSourceStamp::read(path).ok()==Some(stamp)).then_some((ms,frames))
}

#[cfg(any(target_os="linux",test))]
fn replay_terminal_decoded_frames(text:&str)->Option<u64>{
    let mut frame=None;
    let mut prior=0;
    let mut end=None;
    for line in text.lines().filter(|line|!line.trim().is_empty()){
        if end.is_some(){return None;}
        if let Some(count)=line.strip_prefix("frame="){
            if frame.replace(count.trim().parse::<u64>().ok()?).is_some(){return None;}
        }else if let Some(progress)=line.strip_prefix("progress="){
            let count=frame.take()?;
            if count<prior{return None;}
            match progress{
                "continue"=>prior=count,
                "end"=>end=Some(count),
                _=>return None,
            }
        }
    }
    end.filter(|&count|count>0)
}
// Score only decoded video presentations on the player's container-relative clock.
// Audio and the container's declared duration are never coverage witnesses.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrimFrame { pts: i64, duration: Option<i64>, key: bool }
#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
struct TrimFramesPlan {
    first: usize,
    last: usize,
    copy_aligned: bool,
    first_pts: i64,
    last_pts: i64,
    spans: Vec<(i64, i64)>, // expected clipped [PTS, end), relative to selection
}
#[cfg(any(target_os = "linux", test))]
fn trim_frame_table(text: &str) -> Option<Vec<TrimFrame>> {
    let mut origin = None;
    let mut frames = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('|');
        let kind = fields.next()?;
        let get = |k: &str| fields.clone().filter_map(|f| f.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| v);
        match kind {
            "format" => {
                if origin.is_some() { return None; }
                origin = Some(replay_timestamp_us(get("start_time")?)?);
            }
            "frame" => {
                let pts = replay_timestamp_us(get("pts_time")?)?;
                if frames.last().is_some_and(|f: &TrimFrame| f.pts >= pts) { return None; }
                let duration = match get("duration_time").filter(|s| *s != "N/A").or_else(|| get("pkt_duration_time")) {
                    None | Some("N/A") => None,
                    Some(value) => Some(replay_timestamp_us(value)?),
                };
                if duration.is_some_and(|d| d <= 0) { return None; }
                frames.push(TrimFrame { pts, duration, key: get("key_frame") == Some("1") });
            }
            _ => {}
        }
    }
    let origin = origin?;
    for f in &mut frames { f.pts = f.pts.checked_sub(origin)?; }
    (!frames.is_empty()).then_some(frames)
}

#[cfg(any(target_os = "linux", test))]
fn trim_frame_plan(frames: &[TrimFrame], range: ClipTrimRangeMs) -> Option<TrimFramesPlan> {
    if !range.valid() { return None; }
    let start = i64::try_from(range.start_ms).ok()?.checked_mul(1000)?;
    let end = i64::try_from(range.end_ms).ok()?.checked_mul(1000)?;
    let first = frames.partition_point(|f| f.pts <= start).checked_sub(1)?;
    let last = frames.partition_point(|f| f.pts < end).checked_sub(1)?;
    let mut spans = Vec::new();
    let mut covered = start;
    for i in first..=last {
        let f = frames[i];
        let next = frames.get(i+1).map(|n| n.pts);
        // With no declared duration, the next presentation is the only
        // available display boundary. Never invent a final frame's length.
        let stop = match (f.duration, next) {
            (Some(d), Some(n)) => {
                let declared = f.pts.checked_add(d)?;
                // Individual tick-to-microsecond conversions can differ by 1us.
                if declared < n && declared < end {
                    // Tolerate conversion noise only at an interior sample boundary.
                    // A selection endpoint in a known gap is never a displayed picture.
                    if end <= n || start >= declared || declared.abs_diff(n) > 2 { return None; }
                }
                n.min(end)
            }
            (Some(d), None) => f.pts.checked_add(d)?.min(end),
            (None, Some(n)) => n.min(end),
            (None, None) => return None,
        };
        let left = f.pts.max(start);
        if left.abs_diff(covered) > 2 || stop <= left { return None; }
        spans.push((left - start, stop - start));
        covered = stop;
    }
    // Never extend a final frame to fill even a submillisecond hole in the source.
    if covered != end { return None; }
    let copy_aligned = frames[first].key && frames[first].pts == start &&
        frames[last].duration.and_then(|d| frames[last].pts.checked_add(d)).is_some_and(|p| p.abs_diff(end)<=2);
    Some(TrimFramesPlan { first, last, copy_aligned, first_pts: frames[first].pts, last_pts: frames[last].pts, spans })
}

#[cfg(any(target_os = "linux", test))]
fn trim_output_duration_ms(expected: &TrimFramesPlan, frames: &[TrimFrame], range: ClipTrimRangeMs) -> Option<u64> {
    let candidate = ClipTrimRangeMs { start_ms: 0, end_ms: range.duration_ms() };
    let check = trim_frame_plan(frames, candidate)?;
    // The muxer uses a microsecond time base. Require exact exterior bounds and
    // record the duration of the OUTPUT pictures, not the request or an audio tail.
    let last = frames.last()?;
    let played_us = u64::try_from(last.pts.checked_add(last.duration?)?).ok()?;
    (frames.first()?.pts == 0 && played_us == candidate.end_ms.checked_mul(1000)?
        && check.first == 0 && check.last + 1 == frames.len() && expected.spans.len() == frames.len()
        && check.spans.iter().zip(&expected.spans)
            .all(|(&(a,b), &(x,y))| a.abs_diff(x) <= 2 && b.abs_diff(y) <= 2))
        .then_some(played_us / 1000)
}

#[cfg(target_os = "linux")]
fn trim_probe_frames(probe: &Path, input: &fs::File, current: &impl Fn() -> bool) -> Option<Vec<TrimFrame>> {
    let text = bounded_media_output_with_input(media_command(probe).args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-select_streams","v:0","-show_frames",
        "-show_entries","frame=key_frame,pts_time,duration_time,pkt_duration_time:format=start_time",
        "-of","compact=p=1:nk=0","-i","/proc/self/fd/0"]),Duration::from_secs(75),current,
        input.try_clone().ok()?.into(), 16 * 1024 * 1024)?;
    trim_frame_table(&text)
}

#[cfg(any(target_os = "linux", test))]
fn trim_endpoint_receipt(plan: &TrimFramesPlan, current: &impl Fn()->bool) -> Option<[(usize,i64);2]> {
    // The endpoint pair belongs to the exact source review after the bounded
    // probe AND its potentially expensive frame-plan construction. Preserve
    // original PTS on a straddling frame rather than rounding to the draft.
    current().then_some([(plan.first,plan.first_pts),(plan.last,plan.last_pts)])
}

#[cfg(target_os = "linux")]
pub(crate) fn trim_preview_endpoints(input: &fs::File, range: impl Into<ClipTrimRangeMs>, current: &impl Fn()->bool)
    -> Option<[(usize, i64); 2]>
{
    let range = range.into();
    if !range.valid() || !current() { return None; }
    let frames = trim_probe_frames(&find_executable_in_path("ffprobe")?, input, current)?;
    let plan = trim_frame_plan(&frames, range)?;
    trim_endpoint_receipt(&plan,current)
}

#[cfg(test)]
#[test]
fn w52_trim_review_same_picture_straddles_both_endpoints_but_revocation_retires_pair() {
    // A real VFR picture covers the entire sub-frame selection even though
    // its original start precedes both requested endpoints.
    let src = [
        TrimFrame { pts:0,duration:Some(37_000),key:true },
        TrimFrame { pts:37_000,duration:Some(88_000),key:false },
    ];
    let range=ClipTrimRangeMs { start_ms:38,end_ms:111 };
    let plan=trim_frame_plan(&src,range).unwrap();
    assert_eq!(plan.spans,vec![(0,73_000)]);
    assert_eq!(trim_endpoint_receipt(&plan,&||true),Some([(1,37_000),(1,37_000)]));
    assert_eq!(trim_endpoint_receipt(&plan,&||false),None);
    assert!(trim_frame_plan(&src,ClipTrimRangeMs { start_ms:38,end_ms:126 }).is_none());
}

#[cfg(any(target_os = "linux", test))]
fn trim_frame_hashes(text: &str) -> Option<(&str,Vec<&str>)> {
    let mut dimensions = None;
    let mut sha = false;
    let mut hashes = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("#dimensions 0:") { dimensions = Some(v.trim()); continue; }
        if let Some(v) = line.strip_prefix("#hash:") { sha = v.trim().eq_ignore_ascii_case("SHA256"); continue; }
        if line.starts_with('#') || line.trim().is_empty() { continue; }
        let fields: Vec<_> = line.split(',').map(str::trim).collect();
        if fields.len() != 6 || fields[0] != "0" || fields[4].parse::<usize>().ok()? == 0
            || fields[5].len() != 64 || !fields[5].bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        hashes.push(fields[5]);
    }
    let dims = dimensions?;
    let (w,h) = dims.split_once('x')?;
    if !sha || hashes.is_empty() || w.parse::<u32>().ok()? == 0 || h.parse::<u32>().ok()? == 0 { return None; }
    Some((dims,hashes))
}

#[cfg(target_os = "linux")]
fn trim_picture_witness(ffmpeg:&Path, input:&fs::File, select:Option<&TrimFramesPlan>,
    current:&impl Fn()->bool) -> Option<String> {
    let mut cmd=media_command(ffmpeg);
    cmd.args(["-nostdin","-v","error","-xerror","-protocol_whitelist","file","-format_whitelist",TRIM_FORMATS,
        "-i","/proc/self/fd/0","-map","0:v:0","-an","-sn","-dn"]);
    if let Some(p) = select {
        cmd.args(["-vf",&format!("trim=start_frame={}:end_frame={}",p.first,p.last.checked_add(1)?)]);
    }
    cmd.args(["-fps_mode","passthrough","-enc_time_base:v","1:1000000","-c:v","rawvideo","-threads:v","1",
        "-f","framehash","-hash","sha256","pipe:1"]);
    bounded_media_output_with_input(&mut cmd,Duration::from_secs(90),current,input.try_clone().ok()?.into(),16*1024*1024)
}

#[cfg(any(target_os = "linux", test))]
fn trim_frames_equal(a:&str,b:&str,count:usize)->bool {
    matches!((trim_frame_hashes(a),trim_frame_hashes(b)),(Some(x),Some(y)) if x.1.len()==count && x==y)
}

// The recording producer and the native gallery player share one 48kHz stereo AAC format.
// A positive layout is not yet proof of audible coverage. Measure decoded sample counts
// on the same container-relative clock as the video; never infer audio from video length.
#[cfg(any(target_os="linux",test))]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum TrimAudioPlan {
    Silent,
    Samples { first:i64, end:i64, selection_start:i64 },
}
#[cfg(any(target_os="linux",test))]
impl TrimAudioPlan {
    fn selected(source:(i64,i64), track:Option<(i64,i64)>, range:ClipTrimRangeMs)->Option<Self>{
        if !range.valid(){return None;}
        let start=i64::try_from(range.start_ms).ok()?.checked_mul(48)?;
        let stop=i64::try_from(range.end_ms).ok()?.checked_mul(48)?;
        let (mut first,mut end)=source;
        if let Some((lo,hi))=track {
            // Decoders may emit the remainder of a *final coded AAC unit* beyond
            // the MP4 edit/sample end. Never export those padding samples. Conversely,
            // a truncated decode cannot turn a longer declared track into a valid cut.
            if hi<=lo || hi>end || lo<first.saturating_sub(1) {return None;}
            first=first.max(lo);end=end.min(hi);
        }
        let first=first.max(start);let end=end.min(stop);
        (end>first).then_some(Self::Samples { first,end,selection_start:start })
    }
    fn filter(self)->Option<String>{
        let Self::Samples{first,end,selection_start}=self else{return None;};
        // N is the number of previously consumed samples (not a video-frame ordinal).
        // Only normalize the sample grid AFTER proving the source clock continuity.
        // Subtract the selection start, not the audio's first PTS: retain a delayed track.
        Some(format!("asettb=1/48000,asetpts=STARTPTS+N,atrim=start_pts={first}:end_pts={end},asetpts=PTS-{selection_start}"))
    }
}
#[cfg(any(target_os="linux",test))]
fn trim_clock_ratio(stream:&serde_json::Value)->Option<(i128,i128)>{
    let (n,d)=stream.get("time_base")?.as_str()?.split_once('/')?;
    let n=i128::from(n.parse::<u32>().ok()?);
    let d=i128::from(d.parse::<u32>().ok()?);
    (n>0 && d>0).then_some((n,d))
}
#[cfg(any(target_os="linux",test))]
fn trim_exact_samples(ticks:i64,(n,d):(i128,i128))->Option<i64>{
    let value=i128::from(ticks).checked_mul(n)?.checked_mul(48_000)?;
    (value%d==0).then(||i64::try_from(value/d).ok()).flatten()
}
#[cfg(any(target_os="linux",test))]
fn trim_origin_samples(report:&serde_json::Value)->Option<i64>{
    let us=replay_timestamp_us(report.get("format")?.get("start_time")?.as_str()?)?;
    // The demuxer's common start_time is reported at AV_TIME_BASE precision.
    let t=i128::from(us)*48_000;
    i64::try_from((t+if t<0{-500_000}else{500_000})/1_000_000).ok()
}
#[cfg(any(target_os="linux",test))]
fn trim_decoded_pcm(text:&str,tick_samples:u64)->Option<(i64,i64)>{
    if !(1..=48).contains(&tick_samples){return None;}
    let mut first=None::<i64>; let mut end=None::<i64>;
    let mut tb=false; let mut pcm=false; let mut rate=false;
    for line in text.lines().map(str::trim){
        if line.starts_with('#') {
            if let Some(v)=line.strip_prefix("#tb 0:"){if tb||v.trim()!="1/48000"{return None;}tb=true;}
            if let Some(v)=line.strip_prefix("#codec_id 0:"){if pcm||v.trim()!="pcm_s16le"{return None;}pcm=true;}
            if let Some(v)=line.strip_prefix("#sample_rate 0:"){if rate||v.trim()!="48000"{return None;}rate=true;}
            continue;
        }
        if line.is_empty(){continue;}
        let mut col=line.split(',').map(str::trim);
        if col.next()? != "0"{return None;}
        let dts=col.next()?.parse::<i64>().ok()?; let pts=col.next()?.parse::<i64>().ok()?;
        let n=col.next()?.parse::<i64>().ok()?; let bytes=col.next()?.parse::<i64>().ok()?;
        if pts!=dts||n<=0||bytes!=n.checked_mul(4)?{return None;}
        let cursor=end.unwrap_or(pts);
        // Matroska can round each 1024-sample AAC timestamp to its ms tick.
        // Bound each observation against a *single* sample-count origin. Never
        // compound per-packet tolerances or conceal actual gaps/overlaps.
        if pts.abs_diff(cursor)>tick_samples.saturating_sub(1){return None;}
        first.get_or_insert(pts); end=Some(cursor.checked_add(n)?);
    }
    if !tb||!pcm||!rate{return None;}
    Some((first?,end?))
}
#[cfg(target_os="linux")]
fn trim_source_audio(ffmpeg:&Path,probe:&Path,input:&fs::File,range:ClipTrimRangeMs,current:&impl Fn()->bool)->Option<TrimAudioPlan>{
    let layout=bounded_media_output_with_input(media_command(probe).args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-select_streams","a","-show_entries",
        "stream=index,codec_name,sample_rate,channels,time_base,start_pts,duration_ts:format=start_time",
        "-of","json","-i","/proc/self/fd/0"]),Duration::from_secs(15),current,input.try_clone().ok()?.into(),64*1024)?;
    if !game_audio_layout(&layout)? {return Some(TrimAudioPlan::Silent);}
    let r:serde_json::Value=serde_json::from_str(&layout).ok()?; let s=r.get("streams")?.get(0)?;
    let ratio=trim_clock_ratio(s)?;
    let tick=u64::try_from((ratio.0*48_000+ratio.1-1)/ratio.1).ok()?;
    let track=match s.get("duration_ts"){
        None=>None, // Finalized Matroska often has no per-track duration; use the actual decoder EOF.
        Some(d)=>{
            let d=d.as_i64()?; if d<=0{return None;}
            let lo=s.get("start_pts")?.as_i64()?;let hi=lo.checked_add(d)?;
            let origin=trim_origin_samples(&r)?;
            Some((trim_exact_samples(lo,ratio)?.checked_sub(origin)?,trim_exact_samples(hi,ratio)?.checked_sub(origin)?))
        }
    };
    let pcm=bounded_media_output_with_input(media_command(ffmpeg).args(["-nostdin","-v","error","-xerror",
        "-copyts","-start_at_zero","-protocol_whitelist","file","-format_whitelist",TRIM_FORMATS,
        "-i","/proc/self/fd/0","-map","0:a:0","-vn","-sn","-dn","-af","asettb=1/48000",
        "-c:a","pcm_s16le","-enc_time_base:a","1:48000","-avoid_negative_ts","disabled","-f","framecrc","pipe:1"]),
        Duration::from_secs(90),current,input.try_clone().ok()?.into(),16*1024*1024)?;
    TrimAudioPlan::selected(trim_decoded_pcm(&pcm,tick)?,track,range)
}
// FFprobe demuxed presentation packets, not the AAC codec's nominal 1024 samples.
// An MP4 last packet may carry a shorter declared duration. Discarded priming
// and explicit end padding are never accepted as content or timing tolerance.
#[cfg(any(target_os="linux",test))]
fn trim_audio_matches(plan:TrimAudioPlan,text:&str)->Option<()>{
    let has=game_audio_layout(text)?;
    let r:serde_json::Value=serde_json::from_str(text).ok()?;
    let packets=r.get("packets")?.as_array()?;
    let TrimAudioPlan::Samples{first,end,selection_start}=plan else{return (!has && packets.is_empty()).then_some(());};
    if !has{return None;}
    let s=r.get("streams")?.get(0)?;let stream=s.get("index")?.as_u64()?;
    let ratio=trim_clock_ratio(s)?;let origin=trim_origin_samples(&r)?;
    let mut raw_end=None; let mut audible_first=None;let mut audible_end=None;
    for (i,p) in packets.iter().enumerate(){
        if p.get("stream_index")?.as_u64()?!=stream{return None;}
        let flags=p.get("flags")?.as_str()?; if flags.contains('C'){return None;}
        let at=trim_exact_samples(p.get("pts")?.as_i64()?,ratio)?.checked_sub(origin)?;
        let len=trim_exact_samples(p.get("duration")?.as_i64()?,ratio)?;
        if !(1..=1024).contains(&len)||raw_end.is_some_and(|prior|prior!=at){return None;}
        let next=at.checked_add(len)?;raw_end=Some(next);
        let (mut skip,mut discard)=(0i64,0i64);
        if let Some(data)=p.get("side_data_list"){
            match data.as_array()?.as_slice(){
                []=>{},
                [d] if d.get("side_data_type")?.as_str()==Some("Skip Samples")=>{
                    skip=i64::try_from(d.get("skip_samples")?.as_u64()?).ok()?;
                    discard=i64::try_from(d.get("discard_padding")?.as_u64()?).ok()?;
                }
                _=>return None,
            }
        }
        if skip.checked_add(discard)?>len||(skip>0&&i!=0)||(discard>0&&i+1!=packets.len()){return None;}
        let lo=at.checked_add(skip)?;let hi=next.checked_sub(discard)?;
        if lo==hi{continue;} if flags.contains('D')||audible_end.is_some_and(|old|old!=lo){return None;}
        audible_first.get_or_insert(lo);audible_end=Some(hi);
    }
    (audible_first?==first.checked_sub(selection_start)? && audible_end?==end.checked_sub(selection_start)?).then_some(())
}
#[cfg(target_os="linux")]
const TRIM_AAC_ARGS:[&str;10]=["-c:a","aac","-ar:a","48000","-b:a","128k","-threads:a","1","-flags:a","+global_header"];

// AAC is lossy: a decoded source PCM hash cannot equal the decoded result.
// Obtain the AAC access-unit hashes from a separate audio-only encoding of
// the pinned, sample-exact original selection. Compare to actual muxed bytes,
// not to another stream label or to the encoder's exit status.
#[cfg(target_os="linux")]
fn trim_audio_reference(ffmpeg:&Path,source:&fs::File,plan:TrimAudioPlan,range:ClipTrimRangeMs,current:&impl Fn()->bool)->Option<String>{
    let filter=plan.filter()?;let dur=trim_seconds_text(range.duration_ms());
    let mut cmd=media_command(ffmpeg);
    cmd.args(["-nostdin","-v","error","-xerror","-copyts","-start_at_zero","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-i","/proc/self/fd/0","-map","0:a:0","-vn","-sn","-dn","-af",&filter])
        .args(TRIM_AAC_ARGS).args(["-t",&dur,"-avoid_negative_ts","disabled","-f","framehash","-hash","sha256","pipe:1"]);
    bounded_media_output_with_input(&mut cmd,Duration::from_secs(90),current,source.try_clone().ok()?.into(),16*1024*1024)
}
#[cfg(any(target_os="linux",test))]
fn trim_audio_payload_matches(reference:&str,stage:&str)->Option<()>{
    let data:serde_json::Value=serde_json::from_str(stage).ok()?;
    let packets=data.get("packets")?.as_array()?; if packets.is_empty(){return None;}
    let mut rows=reference.lines().map(str::trim).filter(|s|!s.is_empty()&&!s.starts_with('#'));
    if !reference.lines().any(|s|s.trim()=="#hash: SHA256") || !reference.lines().any(|s|s.trim()=="#codec_id 0: aac"){return None;}
    for packet in packets {
        let mut cols=rows.next()?.split(',').map(str::trim);
        if cols.next()? != "0" {return None;}
        let len=cols.nth(3)?.parse::<usize>().ok()?; let hash=cols.next()?;
        let (kind,actual)=packet.get("data_hash")?.as_str()?.split_once(':')?;
        if len==0||cols.next().is_some()||hash.len()!=64||!hash.bytes().all(|b|b.is_ascii_hexdigit())
            ||!kind.eq_ignore_ascii_case("sha256")||!hash.eq_ignore_ascii_case(actual){return None;}
    }
    rows.next().is_none().then_some(())
}

#[cfg(target_os="linux")]
fn trim_output_audio(probe:&Path,stage:&fs::File,plan:TrimAudioPlan,reference:Option<&str>,current:&impl Fn()->bool)->Option<()>{
    let out=bounded_media_output_with_input(media_command(probe).args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-select_streams","a","-show_packets","-show_streams","-show_data_hash","sha256","-show_entries",
        "packet=stream_index,pts,duration,flags,data_hash:packet_side_data=side_data_type,skip_samples,discard_padding:stream=index,codec_name,sample_rate,channels,time_base:format=start_time",
        "-of","json","-i","/proc/self/fd/0"]),Duration::from_secs(75),current,stage.try_clone().ok()?.into(),16*1024*1024)?;
    trim_audio_matches(plan,&out)?;
    match (plan,reference) {
        (TrimAudioPlan::Silent,None)=>Some(()),
        (TrimAudioPlan::Samples{..},Some(reference))=>trim_audio_payload_matches(reference,&out),
        _=>None,
    }
}

#[cfg(target_os = "linux")]
fn trim_mux_attempt(ffmpeg: &Path, input: &fs::File, output: &mut fs::File, range: ClipTrimRangeMs,
    plan: &TrimFramesPlan, audio_plan: TrimAudioPlan, copy: bool, current: &impl Fn()->bool, size_ok:&impl Fn(u64)->bool) -> Option<()> {
    use std::io::{Seek, SeekFrom};
    use std::process::Stdio;
    // Only discard this job's private candidate between attempts, never a source or published name.
    if !current() { return None; }
    output.set_len(0).ok()?;
    output.seek(SeekFrom::Start(0)).ok()?;
    let mut cmd = media_command(ffmpeg);
    cmd.args(["-nostdin","-y","-v","error","-xerror","-protocol_whitelist","file","-format_whitelist",TRIM_FORMATS]);
    let seek = trim_seconds_text(range.start_ms);
    if copy { cmd.args(["-ss",&seek]); }
    else { cmd.args(["-copyts","-start_at_zero"]); }
    cmd.args(["-i","/proc/self/fd/0","-map","0:v:0","-sn","-dn"]);
    if audio_plan==TrimAudioPlan::Silent {cmd.arg("-an");} else {cmd.args(["-map","0:a:0"]);}
    if copy {
        cmd.args(["-c","copy"]);
    } else {
        // Decode through the GOP and select displayed frame ordinals from the same v:0
        // decoder used by review. Clip a straddling first/last frame to the actual interval.
        let start = i64::try_from(range.start_ms).ok()?.checked_mul(1000)?;
        let last_duration = plan.spans.last()?.1 - plan.spans.last()?.0;
        let video = format!("trim=start_frame={}:end_frame={},settb=1/1000000,setpts=max(0\\,PTS-{})",
            plan.first, plan.last.checked_add(1)?, start);
        if let Some(filter)=audio_plan.filter(){cmd.args(["-af",&filter]).args(TRIM_AAC_ARGS);}
        let last_packet = plan.spans.len().checked_sub(1)?;
        let bsf = format!("setts=duration=if(eq(N\\,{last_packet})\\,{last_duration}\\,DURATION)");
        // Never silently convert a lossy substitute into an exact match: raw decoded
        // frame fingerprints below must still agree. An unavailable encoder is failure.
        cmd.args(["-vf",&video,"-c:v","libx264","-preset","ultrafast","-qp","0","-bf","0",
            "-threads:v","2","-fps_mode","passthrough","-enc_time_base:v","1:1000000",
            "-bsf:v",&bsf]);
    }
    let duration = trim_seconds_text(range.duration_ms());
    if audio_plan!=TrimAudioPlan::Silent {cmd.args(["-movie_timescale","6000000"]);} // exact 48k sample and microsecond video edit units
    cmd.args(["-t",&duration,"-video_track_timescale","1000000","-avoid_negative_ts","disabled",
        "-f","mp4","/proc/self/fd/1"]);
    let mut child=cmd.stdin(Stdio::from(input.try_clone().ok()?)).stdout(Stdio::from(output.try_clone().ok()?))
        .stderr(Stdio::null()).spawn().ok()?;
    let until=Instant::now()+Duration::from_secs(90);
    loop {
        if !current() || Instant::now()>=until || !output.metadata().is_ok_and(|m|size_ok(m.len().max(1))) {
            terminate_and_reap(&mut child); return None;
        }
        match child.try_wait() {
            Ok(Some(status)) => return status.success().then_some(()),
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) if e.kind()==io::ErrorKind::Interrupted=>continue,
            Err(_) => {terminate_and_reap(&mut child); return None;}
        }
    }
}
#[cfg(target_os = "linux")]
fn render_proved_trim(ffmpeg:&Path,probe:&Path,input:&fs::File,output:&mut fs::File,range:ClipTrimRangeMs,
    current:&impl Fn()->bool,size_ok:&impl Fn(u64)->bool)->Result<(TrimSourceStamp,u64),&'static str>{
    use std::os::unix::fs::MetadataExt;
    const UNPROVED:&str="Could not verify the selected video frames; original recording kept";
    let source=trim_probe_frames(probe,input,current).ok_or(UNPROVED)?;
    let plan=trim_frame_plan(&source,range).ok_or(UNPROVED)?;
    const AUDIO_UNPROVED:&str="Could not verify the selected audio samples; original recording kept";
    let audio=trim_source_audio(ffmpeg,probe,input,range,current).ok_or(AUDIO_UNPROVED)?;
    let audio_reference=if audio==TrimAudioPlan::Silent{None}else{
        Some(trim_audio_reference(ffmpeg,input,audio,range,current).ok_or(AUDIO_UNPROVED)?)
    };
    let mut audio_rejected=false;
    let reference=trim_picture_witness(ffmpeg,input,Some(&plan),current).ok_or(UNPROVED)?;
    if !trim_frame_hashes(&reference).is_some_and(|(_,v)|v.len()==plan.spans.len()){return Err(UNPROVED);}
    for copy in [true,false] {
        if !current(){return Err("Recording source authorization changed");}
        // A video keyframe says nothing about the boundary of an audible AAC unit.
        if copy && (!plan.copy_aligned || audio!=TrimAudioPlan::Silent) {continue;}
        if trim_mux_attempt(ffmpeg,input,output,range,&plan,audio,copy,current,size_ok).is_none() {continue;}
        let m=output.metadata().map_err(|_|UNPROVED)?;
        let stamp=TrimSourceStamp{len:m.len(),modified:m.modified().map_err(|_|UNPROVED)?,
            unix:(m.dev(),m.ino(),m.ctime(),m.ctime_nsec())};
        if !trim_asset_metadata_matches(output,stamp){return Err(UNPROVED);}
        let Some(measured_ms) = trim_probe_frames(probe,output,current)
            .and_then(|f|trim_output_duration_ms(&plan,&f,range)) else {continue;};
        if trim_output_audio(probe,output,audio,audio_reference.as_deref(),current).is_none(){audio_rejected=true;continue;}
        if !trim_picture_witness(ffmpeg,output,None,current)
            .is_some_and(|hashes|trim_frames_equal(&reference,&hashes,plan.spans.len())) {continue;}
        if !current(){return Err("Recording source authorization changed");}
        if !trim_asset_metadata_matches(output,stamp){return Err(UNPROVED);}
        return Ok((stamp,measured_ms));
    }
    Err(if audio_rejected {AUDIO_UNPROVED} else {UNPROVED})
}

#[cfg(test)]
mod w52_selected_audio {
    use super::*;
    use serde_json::{Value,json};

    fn crc(frames:&[(i64,i64)])->String{
        let mut s=String::from("#tb 0: 1/48000\n#codec_id 0: pcm_s16le\n#sample_rate 0: 48000\n");
        for &(pts,n) in frames {s.push_str(&format!("0, {pts}, {pts}, {n}, {}, 0x00000000\n",n*4));}s
    }
    fn stream()->Value{json!({"index":1,"codec_name":"aac","channels":2,"sample_rate":"48000","time_base":"1/48000"})}
    fn packet(at:i64,len:i64)->Value{json!({"stream_index":1,"pts":at,"duration":len,"flags":"K_"})}
    fn trimmed(at:i64,len:i64,skip:i64,tail:i64)->Value{
        let mut p=packet(at,len);
        p["side_data_list"]=json!([{"side_data_type":"Skip Samples","skip_samples":skip,"discard_padding":tail}]);p
    }
    fn report(packets:Vec<Value>)->String{json!({"format":{"start_time":"0.000000"},"streams":[stream()],"packets":packets}).to_string()}

    #[test]
    fn nonkey_vfr_short_tail_slices_samples_without_moving_the_video_pts(){
        let range=ClipTrimRangeMs{start_ms:38,end_ms:111};
        let video=[
            TrimFrame{pts:0,duration:Some(37_000),key:true},
            TrimFrame{pts:37_000,duration:Some(61_000),key:false},
            TrimFrame{pts:98_000,duration:Some(13_000),key:false},
        ];
        let v=trim_frame_plan(&video,range).unwrap();
        assert!(!v.copy_aligned);assert_eq!(v.first_pts,37_000);
        assert_eq!(v.spans,vec![(0,60_000),(60_000,73_000)]);
        // Decoder returned full last AAC unit. The MP4 presentation ends at sample
        // 5000 (shorter than video); frame 37ms straddles the requested 38ms cut.
        let a=TrimAudioPlan::selected((0,5120),Some((0,5000)),range).unwrap();
        assert_eq!(a.filter().unwrap(),"asettb=1/48000,asetpts=STARTPTS+N,atrim=start_pts=1824:end_pts=5000,asetpts=PTS-1824");
        let good=vec![trimmed(-1024,1024,1024,0),packet(0,1024),packet(1024,1024),packet(2048,1024),trimmed(3072,1024,0,920)];
        assert_eq!(trim_audio_matches(a,&report(good.clone())),Some(()));
        let mut bad=good.clone();bad.pop();assert_eq!(trim_audio_matches(a,&report(bad)),None);
        let mut bad=good.clone();bad[4]=trimmed(3072,1024,0,919);assert_eq!(trim_audio_matches(a,&report(bad)),None);
        let mut bad=good.clone();bad[2]["pts"]=json!(1025);assert_eq!(trim_audio_matches(a,&report(bad)),None);
        let mut bad=good;bad[0]=trimmed(-1024,1024,1023,0);assert_eq!(trim_audio_matches(a,&report(bad)),None);
    }
    #[test]
    fn source_timestamps_allow_clock_quantization_not_drift_or_false_eof(){
        // Equivalent of real millisecond ticks 0,21,43,64,85; actual decoded samples stay exact.
        assert_eq!(trim_decoded_pcm(&crc(&[(0,1024),(1008,1024),(2064,1024),(3072,1024),(4080,1024)]),48),Some((0,5120)));
        assert_eq!(trim_decoded_pcm(&crc(&[(0,1024),(1025,1024)]),1),None);
        assert_eq!(trim_decoded_pcm(&crc(&[(0,1024),(1056,1024),(2112,1024)]),48),None);
        assert_eq!(trim_decoded_pcm(&crc(&[]),48),None);
        let range=ClipTrimRangeMs{start_ms:20,end_ms:80};
        assert!(TrimAudioPlan::selected((0,3000),Some((0,3100)),range).is_none());
        assert!(TrimAudioPlan::selected((4000,6000),None,range).is_none());
        assert!(TrimAudioPlan::selected((0,3000),None,ClipTrimRangeMs{start_ms:20,end_ms:20}).is_none());
    }
    #[test]
    fn equal_audio_span_with_different_or_missing_encoded_access_units_is_not_success(){
        let a="0".repeat(64);let b="1".repeat(64);
        let reference=format!("#hash: SHA256\n#codec_id 0: aac\n0,-1024,-1024,1024,17,{a}\n0,0,0,600,11,{b}\n");
        let row=|hash:&str|json!({"data_hash":format!("SHA256:{hash}")});
        let report=|p:Vec<Value>|json!({"packets":p}).to_string();
        assert_eq!(trim_audio_payload_matches(&reference,&report(vec![row(&a),row(&b)])),Some(()));
        assert_eq!(trim_audio_payload_matches(&reference,&report(vec![row(&a),row(&a)])),None);
        assert_eq!(trim_audio_payload_matches(&reference,&report(vec![row(&a)])),None);
        assert_eq!(trim_audio_payload_matches(&reference,&report(vec![row(&a),row(&b),row(&b)])),None);
    }
    #[test]
    fn explicit_silence_and_delayed_audio_do_not_alias_or_shift_to_zero(){
        let silent=r#"{"streams":[],"packets":[],"format":{"start_time":"0.000000"}}"#;
        assert_eq!(trim_audio_matches(TrimAudioPlan::Silent,silent),Some(()));
        assert!(trim_audio_matches(TrimAudioPlan::Silent,r#"{"packets":[]}"#).is_none());
        let range=ClipTrimRangeMs{start_ms:20,end_ms:80};
        let a=TrimAudioPlan::selected((1200,1800),None,range).unwrap();
        assert_eq!(trim_audio_matches(a,silent),None);
        let delayed=report(vec![trimmed(-784,1024,1024,0),packet(240,600)]);
        assert_eq!(trim_audio_matches(a,&delayed),Some(()));
        assert_eq!(trim_audio_matches(TrimAudioPlan::Silent,&delayed),None);
        assert_eq!(trim_audio_matches(a,&report(vec![packet(0,600)])),None);
        assert_eq!(trim_audio_matches(a,&report(vec![trimmed(240,600,600,0)])),None);
        assert_eq!(trim_audio_matches(a,&report(vec![trimmed(240,600,601,0)])),None);
        let mut shifted:Value=serde_json::from_str(&delayed).unwrap();
        shifted["format"]["start_time"]=json!("1.000000");
        assert_eq!(trim_audio_matches(a,&shifted.to_string()),None);
        for p in shifted["packets"].as_array_mut().unwrap(){p["pts"]=json!(p["pts"].as_i64().unwrap()+48_000);}
        assert_eq!(trim_audio_matches(a,&shifted.to_string()),Some(()));
    }

    #[test]
    fn m29x_manual_audio_coverage_rejects_truncated_empty_or_gapped_aac_streams() {
        let mut video_lines = String::new();
        for i in 0..20u64 {
            let flags = if i == 0 { "K__" } else { "___" };
            video_lines.push_str(&format!(
                "packet|pts_time={}|duration_time=0.100000|flags={flags}\n",
                replay_microseconds_text(i * 100_000)
            ));
        }
        video_lines.push_str("format|start_time=0.000000\n");
        let video = manual_output_video_coverage(&video_lines, 20).unwrap();
        assert_eq!(video.duration_ms, 2_000);

        // MP4 (1/48000) stream header alone passes layout check, but empty,
        // priming-only, early-truncated, gapped, and stretched AAC fail coverage.
        let empty = report(vec![]);
        assert_eq!(game_audio_layout(&empty), Some(true));
        assert!(manual_aac_coverage(&empty, video).is_none());

        let priming_only = report(vec![trimmed(-1024, 1024, 1024, 0)]);
        assert!(manual_aac_coverage(&priming_only, video).is_none());

        let truncated: Vec<Value> = (0..24).map(|k| packet(k * 1024, 1024)).collect();
        assert!(manual_aac_coverage(&report(truncated), video).is_none());

        let mut gapped: Vec<Value> = vec![trimmed(-1024, 1024, 1024, 0)];
        for k in 0..93 {
            if k == 40 { continue; }
            gapped.push(packet(k * 1024, 1024));
        }
        gapped.push(trimmed(93 * 1024, 1024, 0, 256));
        assert!(manual_aac_coverage(&report(gapped), video).is_none());

        let stretched: Vec<Value> = (0..141).map(|k| packet(k * 1024, 1024)).collect();
        assert!(manual_aac_coverage(&report(stretched), video).is_none());

        let mut synced = vec![trimmed(-1024, 1024, 1024, 0)];
        for k in 0..93 {
            synced.push(packet(k * 1024, 1024));
        }
        synced.push(trimmed(93 * 1024, 1024, 0, 256));
        let synced_report = report(synced);
        assert_eq!(manual_aac_coverage(&synced_report, video), Some(()));
        assert_eq!(
            verify_manual_video_and_audio(&video_lines, 20, Some(2_000), Some(&synced_report))
                .map(|v| v.duration_ms),
            Some(2_000)
        );
        // Stretched MP4 video metadata must fail even with valid synced audio.
        assert!(
            verify_manual_video_and_audio(&video_lines, 20, Some(3_000), Some(&synced_report)).is_none()
        );

        // Matroska (1/1000) quantized 1024-sample AAC ticks.
        let mkv_stream = || json!({
            "index": 1, "codec_name": "aac", "channels": 2,
            "sample_rate": "48000", "time_base": "1/1000"
        });
        let mkv_report = |packets: Vec<Value>| {
            json!({"format": {"start_time": "0.000000"}, "streams": [mkv_stream()], "packets": packets})
                .to_string()
        };
        assert!(manual_aac_coverage(&mkv_report(vec![]), video).is_none());
        let mut mkv_priming = trimmed(-21, 21, 1024, 0);
        mkv_priming["flags"] = json!("K_D");
        assert!(manual_aac_coverage(&mkv_report(vec![mkv_priming.clone()]), video).is_none());

        let mkv_pts = |k: i64| (k * 1024 * 1000 + 24_000) / 48_000;
        let mkv_short: Vec<Value> = (0..20)
            .map(|k| packet(mkv_pts(k), mkv_pts(k + 1) - mkv_pts(k)))
            .collect();
        assert!(manual_aac_coverage(&mkv_report(mkv_short), video).is_none());

        let mut mkv_good = vec![mkv_priming];
        for k in 0..94i64 {
            let p = mkv_pts(k);
            mkv_good.push(packet(p, mkv_pts(k + 1) - p));
        }
        assert_eq!(manual_aac_coverage(&mkv_report(mkv_good.clone()), video), Some(()));

        // Adding a mid-stream dropout or an overlong tail fails Matroska coverage.
        let mut mkv_gapped = mkv_good.clone();
        mkv_gapped.remove(45);
        assert!(manual_aac_coverage(&mkv_report(mkv_gapped), video).is_none());
        let mut mkv_tail = mkv_good;
        for k in 94..140i64 {
            let p = mkv_pts(k);
            mkv_tail.push(packet(p, mkv_pts(k + 1) - p));
        }
        assert!(manual_aac_coverage(&mkv_report(mkv_tail), video).is_none());
    }
}

#[cfg(test)]
mod w35_frame_trim {
    use super::*;
    fn range(s:u32,e:u32)->ClipTrimRangeMs{ClipTrimRange{start_secs:s,end_secs:e}.into()}
    fn f(pts:i64,duration:i64,key:bool)->TrimFrame{TrimFrame{pts,duration:Some(duration),key}}
    fn hashes(values:&[u8])->String{
        let mut s=String::from("#hash: SHA256\n#dimensions 0: 16x16\n");
        for (n,v) in values.iter().enumerate(){
            s.push_str(&format!("0, {n}, {n}, 1, 384, {}\n",format!("{v:02x}").repeat(32)));
        }
        s
    }
    #[test]
    fn nonzero_origin_vfr_and_half_open_last_preview_use_display_pts(){
        let data="frame|key_frame=1|pts_time=7.250000|duration_time=1.200000\nframe|key_frame=0|pts_time=8.450000|duration_time=0.100000\nframe|pts_time=8.550000|duration_time=0.400000\nframe|pts_time=8.950000|duration_time=0.700000\nformat|start_time=7.250000";
        let parsed=trim_frame_table(data).unwrap();
        let p=trim_frame_plan(&parsed,range(1,2)).unwrap();
        assert_eq!((p.first,p.last,p.first_pts,p.last_pts),(0,3,0,1_700_000));
        assert!(!p.copy_aligned);
        assert_eq!(p.spans,vec![(0,200_000),(200_000,300_000),(300_000,700_000),(700_000,1_000_000)]);
        let good=[f(0,200_000,true),f(200_000,100_000,false),f(300_000,400_000,false),f(700_000,300_000,false)];
        assert_eq!(trim_output_duration_ms(&p,&good,range(1,2)),Some(1000));
        assert!(trim_output_duration_ms(&p,&good[..3],range(1,2)).is_none());
        let mut stretched=good;stretched[3].duration=Some(350_000);
        assert!(trim_output_duration_ms(&p,&stretched,range(1,2)).is_none());
    }
    #[test]
    fn w41_millisecond_cuts_cover_real_presentations_through_the_final_frame() {
        for (total, begin, end, frame_us, expected_first, expected_last) in [
            (500,100,400,100_000,1,3), (9400,9000,9400,100_000,90,93), (1280,0,1280,40_000,0,31),
        ] {
            let cut = ClipTrimRangeMs::checked(begin,end,total).unwrap();
            let n = (total * 1000 / frame_us as u64) as usize;
            let src:Vec<_> = (0..n).map(|i|f(i as i64*frame_us,frame_us,i==0)).collect();
            let plan = trim_frame_plan(&src,cut).unwrap();
            assert_eq!((plan.first,plan.last),(expected_first,expected_last));
            let out:Vec<_> = plan.spans.iter().map(|&(a,b)|f(a,b-a,a==0)).collect();
            assert_eq!(trim_output_duration_ms(&plan,&out,cut),Some((end-begin) as u64));
            let mut cropped=out.clone();
            *cropped.last_mut().unwrap().duration.as_mut().unwrap()-=1;
            assert!(trim_output_duration_ms(&plan,&cropped,cut).is_none());
            assert!(ClipTrimRangeMs::checked(begin,total as i64+1,total).is_none());
            // Even if a container/receipt advertises one extra millisecond,
            // the selected video (not its audio) must cover that endpoint.
            let oversized=ClipTrimRangeMs::checked(begin,total as i64+1,total+1).unwrap();
            assert!(trim_frame_plan(&src,oversized).is_none());
        }
        let short = ClipTrimRangeMs::checked(100,400,500).unwrap();
        // Unequal exposures, both edges inside pictures; do not create a fifth frame.
        let vfr = [f(0,170_000,true), f(170_000,50_000,false), f(220_000,160_000,false), f(380_000,120_000,false)];
        let plan = trim_frame_plan(&vfr,short).unwrap();
        assert_eq!(plan.spans,[(0,70_000),(70_000,120_000),(120_000,280_000),(280_000,300_000)]);
        let gap_edge = [f(0,399_999,true), f(400_001,99_999,false)];
        assert!(trim_frame_plan(&gap_edge,short).is_none());
        assert_eq!(trim_seconds_text(100),"0.100");
        assert_eq!(trim_seconds_text(400),"0.400");
        assert_eq!(trim_seconds_text(9400),"9.400");
        assert!(ClipTrimRangeMs::checked(-1,400,500).is_none());
        assert!(ClipTrimRangeMs::checked(400,400,500).is_none());
        assert!(ClipTrimRangeMs::checked(0,i64::MAX,u64::MAX).is_none());
    }

    #[test]
    fn same_length_wrong_gop_or_alternate_source_never_publishes(){
        let frames=(0..10).map(|i|f(i*1_000_000,1_000_000,i%4==0)).collect::<Vec<_>>();
        let selected=trim_frame_plan(&frames,range(5,9)).unwrap();
        assert_eq!((selected.first,selected.last),(5,8));assert!(!selected.copy_aligned);
        assert!(trim_frame_plan(&frames,range(4,8)).unwrap().copy_aligned);
        assert_eq!(trim_output_duration_ms(&selected,&frames[..4],range(5,9)),Some(4000)); // same clock alone is insufficient
        let want=hashes(&[5,6,7,8]);
        assert!(trim_frames_equal(&want,&hashes(&[5,6,7,8]),4));
        assert!(!trim_frames_equal(&want,&hashes(&[4,5,6,7]),4)); // previous GOP
        assert!(!trim_frames_equal(&want,&hashes(&[5,6,99,8]),4)); // same edges, wrong interior
        assert!(!trim_frames_equal(&want,&hashes(&[5,6,7]),4));
    }
    #[test]
    fn gaps_duplicate_pts_or_audio_only_tail_do_not_prove_coverage(){
        let cut=range(0,2);
        let gap=[f(0,500_000,true),f(650_000,1_350_000,false)];
        assert!(trim_frame_plan(&gap,cut).is_none());
        assert!(trim_frame_plan(&[f(0,1_600_000,true)],cut).is_none());
        let no_last=[TrimFrame{pts:0,duration:None,key:true}];
        assert!(trim_frame_plan(&no_last,cut).is_none());
        assert!(trim_frame_table("frame|pts_time=7.100000\nframe|pts_time=7.100000\nformat|start_time=7.000000").is_none());
        assert!(trim_frame_table("frame|pts_time=N/A\nformat|start_time=7.000000").is_none());
    }

    #[cfg(target_os="linux")]
    #[test]
    #[ignore="Offline synthetic-only integration; requires ffmpeg/ffprobe with libx264"]
    fn non_keyframe_export_proves_actual_decoded_frames_and_retains_source(){
        use std::process::Stdio;
        let ffmpeg=ffmpeg_binary().unwrap();let probe=find_executable_in_path("ffprobe").unwrap();
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("synthetic.mkv");
        let ok=media_command(&ffmpeg).args(["-nostdin","-v","error","-f","lavfi","-i",
            "testsrc2=size=64x48:rate=10:duration=10","-an","-c:v","libx264","-g","40","-keyint_min","40",
            "-sc_threshold","0","-bf","2","-output_ts_offset","7"]).arg(&path)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert!(ok.success());
        let before=fs::read(&path).unwrap();
        let src=fs::File::open(&path).unwrap();let mut stage=tempfile::tempfile().unwrap();
        let denied=render_proved_trim(&ffmpeg,&probe,&src,&mut stage,range(5,9),&||false,&|_|true);
        assert!(denied.is_err());
        let proof=render_proved_trim(&ffmpeg,&probe,&src,&mut stage,range(5,9),&||true,&|_|true).unwrap();
        assert_eq!((proof.0.len,proof.1),(stage.metadata().unwrap().len(),4000));
        assert_eq!(fs::read(&path).unwrap(),before);
    }
}

fn tail_range_ms(total_ms:u64,requested_secs:u32)->Option<(u64,u64)>{
    let length=total_ms.min(u64::from(requested_secs).checked_mul(1000)?);
    (length>0).then_some((total_ms-length,length))
}
fn tail_output_duration_ok(measured:u64, requested:u64)->bool{
    measured>0 && measured.abs_diff(requested)<=250 // bounded encoder timestamp/frame tolerance
}
// Check replay start, continuity and the final presentation using only the
// re-encoded video packets. Container duration can be extended by AAC and
// cannot stand in for the requested video interval.
#[cfg(any(target_os="linux",test))]
#[derive(Clone, Copy, Debug)]
struct ReplayVideoCoverage {
    first_us:i64,
    last_pts_us:i64,
    end_us:i64,
    duration_ms:u64,
}
#[cfg(any(target_os="linux",test))]
fn replay_output_video_timeline(text:&str,requested_ms:u64,decoded_frames:u64)
    ->Option<(ReplayVideoCoverage,Vec<i64>)>
{
    let requested=i64::try_from(requested_ms).ok()?.checked_mul(1000)?;
    let slop=i64::try_from(MAX_CAPTURE_GAP_MS).ok()?.checked_mul(1000)?+2;
    let mut origin=None;
    let mut packets=Vec::new();
    for line in text.lines() {
        let mut fields=line.split('|');
        let kind=fields.next()?;
        let get=|key|fields.clone().filter_map(|f|f.split_once('='))
            .find(|(name,_)|*name==key).map(|(_,value)|value);
        match kind {
            "format" => {
                if origin.replace(replay_timestamp_us(get("start_time")?)?).is_some(){return None;}
            }
            "packet" => {
                let flags=get("flags")?;
                if flags.contains('C')||flags.contains('D')||(packets.is_empty()&&!flags.starts_with('K')){return None;}
                let pts=replay_timestamp_us(get("pts_time")?)?;
                let duration=match get("duration_time"){
                    None|Some("N/A")=>None,
                    Some(raw)=>Some(replay_timestamp_us(raw)?.max(0)),
                };
                packets.push((pts,duration));
            }
            _=>return None,
        }
    }
    // One picture per muxed sample in our replay encoder outputs. A clean
    // process exit after decoding only a subset is not complete playback.
    if u64::try_from(packets.len()).ok()?!=decoded_frames{return None;}
    let first_key_pts=packets.first()?.0;
    // Decode order may differ after that independent start (B frames), but
    // a presentation before the first key is not an independent replay head.
    packets.sort_unstable_by_key(|(pts,_)|*pts);
    if packets.first()?.0!=first_key_pts||packets.windows(2).any(|pair|{
        pair[1].0.checked_sub(pair[0].0).is_none_or(|gap|gap==0||gap>slop)
    }) {return None;}
    let origin=origin?;
    let first=first_key_pts.checked_sub(origin)?;
    let &(last,duration)=packets.last()?;
    // The final sample has no following PTS to expose a stalled encoder.
    // Never let a declared hold longer than one admitted capture interval
    // stand in for the missing video presentations at the end of the tail.
    let duration=duration.filter(|&d|(1..=slop).contains(&d))?;
    let end=last.checked_sub(origin)?.checked_add(duration)?;
    let visible=end.checked_sub(first.max(0))?;
    // Re-encoding an unaligned VFR cut can start/end one admitted frame
    // away, but even a startup tail cannot pass on a token frame near its end.
    if !(requested>0&&first>=-2&&first<=slop.min(requested/2)&&visible>=requested/2
        &&end.abs_diff(requested)<=slop as u64&&visible.abs_diff(requested)<=slop as u64){return None;}
    let duration_ms=u64::try_from(visible).ok()?.checked_add(500)?/1000;
    if duration_ms==0{return None;}
    let video=ReplayVideoCoverage {
        first_us:first_key_pts,last_pts_us:last,end_us:last.checked_add(duration)?,duration_ms
    };
    Some((video,packets.into_iter().map(|(pts,_)|pts).collect()))
}
#[cfg(test)]
fn replay_output_video_coverage(text:&str,requested_ms:u64,decoded_frames:u64)->Option<ReplayVideoCoverage>{
    replay_output_video_timeline(text,requested_ms,decoded_frames).map(|(video,_)|video)
}
#[cfg(test)]
fn replay_output_video_duration_ms(text:&str,requested_ms:u64)->Option<u64>{
    let packets=u64::try_from(text.lines().filter(|line|line.starts_with("packet|")).count()).ok()?;
    replay_output_video_coverage(text,requested_ms,packets).map(|coverage|coverage.duration_ms)
}
#[cfg(test)]
fn replay_output_video_proof(text:&str,requested_ms:u64)->Option<(ReplayVideoCoverage,Vec<i64>)>{
    let frames=u64::try_from(text.lines().filter(|line|line.starts_with("packet|")).count()).ok()?;
    replay_output_video_timeline(text,requested_ms,frames)
}
#[cfg(any(target_os="linux",test))]
fn replay_output_matches_source(output_us:&[i64],source:&ReplaySourceCoverage,segments:usize)->bool{
    // Normalize each track to its first actual video presentation. A shared
    // mux origin may move because of AAC preroll; capture cadence may not.
    // Keep the existing cumulative budget for concat seams, and allow up to
    // two millisecond-rounding steps on both ends of any single frame gap.
    const GAP_ROUNDING_US:i128=4_000;
    let source_ms=&source.pts_ms[..];
    let (Some(&head_out),Some(&head_in))=(output_us.first(),source_ms.first()) else{return false;};
    if output_us.len()!=source_ms.len(){return false;}
    let rounding=i128::from((segments as u64).saturating_add(1).saturating_mul(2000));
    let mut prior_delta=0i128;
    output_us.iter().zip(source_ms).all(|(&out,&input)|{
        let delta=(i128::from(out)-i128::from(head_out))
            -(i128::from(input)-i128::from(head_in))*1000;
        let ok=delta.abs()<=rounding&&(delta-prior_delta).abs()<=GAP_ROUNDING_US;
        prior_delta=delta;
        ok
    })
}
// Native accepted PTS are stored in whole milliseconds; export uses the
// native 1ms timebase and ffprobe prints microseconds. Permit only the two
// timestamp rounding steps (plus its two-microsecond formatting quantum),
// not the capture discontinuity budget, for the final sample's exposure.
#[cfg(any(target_os="linux",test))]
const REPLAY_TERMINAL_ROUNDING_US: u64 = 2_002;

#[cfg(any(target_os="linux",test))]
fn replay_receipt_duration_valid(begin: u64, end: u64, measured_ms: u64) -> bool {
    let Some(requested) = end.checked_sub(begin) else { return false; };
    let max = u64::from(DEFAULT_CLIP_DURATION_SECS)*1000;
    let rounding_ms = REPLAY_TERMINAL_ROUNDING_US / 1000;
    // A valid cut may begin at the first actual captured picture, up to
    // the existing source-gap allowance after its requested start. Anything
    // shorter cannot be the frozen interval, even with a positive duration.
    requested > 0 && requested <= max && measured_ms > 0
        && measured_ms.saturating_add(MAX_CAPTURE_GAP_MS + rounding_ms) >= requested
        && measured_ms <= requested.saturating_add(rounding_ms).min(max)
}

#[cfg(any(target_os="linux",test))]
fn replay_metadata_duration_valid(begin:u64,end:u64,decoded_ms:u64,metadata_ms:u64)->bool {
    replay_receipt_duration_valid(begin,end,decoded_ms)
        && replay_receipt_duration_valid(begin,end,metadata_ms)
        && decoded_ms.abs_diff(metadata_ms) <= REPLAY_TERMINAL_ROUNDING_US/1000
}

#[cfg(any(target_os="linux",test))]
fn replay_output_tail_matches_source(video: ReplayVideoCoverage, source: &ReplaySourceCoverage,
    begin: u64, end: u64) -> bool {
    let (Some(&first), Some(&last)) = (source.pts_ms.first(), source.pts_ms.last()) else { return false; };
    if first < begin || last >= end || first > last
        || !replay_receipt_duration_valid(begin, end, video.duration_ms)
    { return false; }
    let Some(expected) = end.checked_sub(last).and_then(|ms| ms.checked_mul(1000)) else { return false; };
    let Some(actual) = video.end_us.checked_sub(video.last_pts_us)
        .and_then(|us| u64::try_from(us).ok()).filter(|&us| us > 0) else { return false; };
    let Some(visible) = video.end_us.checked_sub(video.first_us)
        .and_then(|us| u64::try_from(us).ok()) else { return false; };
    let max = u64::from(DEFAULT_CLIP_DURATION_SECS)*1_000_000;
    // A final packet with the right PTS but a padded/truncated presentation
    // duration is not the captured half-open tail. Retain the measured
    // terminal duration, never clamp an oversized artifact to 30s in metadata.
    actual.abs_diff(expected) <= REPLAY_TERMINAL_ROUNDING_US
        && visible <= max + 2
}

// The encoder and mux check use the cut length, which excludes any leading
// audio before the first captured picture. The frozen press window still
// bounds the cut, every source PTS and the exposure of the final picture.
#[cfg(any(target_os="linux",test))]
fn replay_verified_video_report(report:&str,window:std::ops::Range<u64>,export_length:u64,
    decoded_frames:u64,source:&ReplaySourceCoverage,segments:usize)->Option<ReplayVideoCoverage>{
    if export_length==0 || export_length>window.end.checked_sub(window.start)? {return None;}
    let (video,pts_us)=replay_output_video_timeline(report,export_length,decoded_frames)?;
    (replay_output_matches_source(&pts_us,source,segments)
        && replay_output_tail_matches_source(video,source,window.start,window.end)).then_some(video)
}

#[cfg(target_os="linux")]
fn probe_replay_video_duration(probe:&Path,stage:&Path,window:std::ops::Range<u64>,export_length:u64,
    decoded_frames:u64,source:ReplaySourceCoverage,segments:usize,current:&impl Fn()->bool)->Option<ReplayVideoCoverage>{
    let file=fs::File::open(stage).ok()?;
    let report=bounded_media_output_with_input(media_command(probe).args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-select_streams","v:0","-show_packets",
        "-show_entries","packet=pts_time,duration_time,flags:format=start_time","-of","compact=p=1:nk=0",
        "-i","/proc/self/fd/0"]),Duration::from_secs(8),current,file.into(),512*1024)?;
    replay_verified_video_report(&report,window,export_length,decoded_frames,&source,segments)
}
// Audio proof for the finalized replay MP4. Both tracks use the same absolute
// container clock. Keep exact 48kHz sample ticks; an AAC track label, packet
// count, or container duration alone does not prove covered audio.
#[cfg(any(target_os="linux",test))]
fn replay_aac_coverage(text:&str,video:ReplayVideoCoverage)->Option<()> {
    const RATE:i128=48_000;
    const AAC_SAMPLES:i64=1024;
    // Two bounded PCM blocks plus one AAC frame of boundary/encoder rounding.
    // The actual excluded end of the last video presentation, not its PTS
    // or a nominal frame rate, closes the audio window.
    const AAC_EDGE_US:i128=MAX_REPLAY_AAC_PREROLL_US as i128;
    const EDGE_US:i128=40_000+AAC_EDGE_US;
    let v:serde_json::Value=serde_json::from_str(text).ok()?;
    let [stream]=v.get("streams")?.as_array()?.as_slice() else{return None;};
    if stream.get("codec_name")?.as_str()!=Some("aac")
        || stream.get("sample_rate")?.as_str()!=Some("48000")
        || stream.get("channels")?.as_u64()!=Some(2){return None;}
    let index=stream.get("index")?.as_u64()?;
    let (num,den)=stream.get("time_base")?.as_str()?.split_once('/')?;
    let num=i128::from(num.parse::<u32>().ok()?);
    let den=i128::from(den.parse::<u32>().ok()?);
    if num==0||den==0{return None;}
    let samples=|tick:i64|->Option<i64>{
        let scaled=i128::from(tick).checked_mul(num)?.checked_mul(RATE)?;
        (scaled%den==0).then(||i64::try_from(scaled/den).ok()).flatten()
    };
    let packets=v.get("packets")?.as_array()?;
    let mut raw_end=None::<i64>;
    let mut first=None::<i64>;
    let mut end=None::<i64>;
    for (i,p) in packets.iter().enumerate(){
        if p.get("stream_index")?.as_u64()!=Some(index){return None;}
        let flags=p.get("flags")?.as_str()?;
        if flags.contains('C'){return None;}
        let pts=samples(p.get("pts")?.as_i64()?)?;
        let duration=samples(p.get("duration")?.as_i64()?)?;
        if !(1..=AAC_SAMPLES).contains(&duration)||raw_end.is_some_and(|prior|pts!=prior){return None;}
        let next=pts.checked_add(duration)?;
        raw_end=Some(next);
        let (mut skip,mut discard)=(0i64,0i64);
        if let Some(side)=p.get("side_data_list"){
            match side.as_array()?.as_slice(){
                []=>{},
                [data] if data.get("side_data_type")?.as_str()==Some("Skip Samples")=>{
                    skip=i64::try_from(data.get("skip_samples")?.as_u64()?).ok()?;
                    discard=i64::try_from(data.get("discard_padding")?.as_u64()?).ok()?;
                }
                _=>return None,
            }
        }
        if skip.checked_add(discard)?>duration || (skip!=0&&i!=0)
            || (discard!=0&&i+1!=packets.len()){return None;}
        let visible_start=pts.checked_add(skip)?;
        let visible_end=next.checked_sub(discard)?;
        if flags.contains('D')&&visible_start!=visible_end{return None;}
        if visible_start==visible_end { continue; } // exact reported priming/padding, not content
        if end.is_some_and(|prior|visible_start!=prior){return None;}
        first.get_or_insert(visible_start);
        end=Some(visible_end);
    }
    let first=i128::from(first?).checked_mul(1_000_000)?;
    let end=i128::from(end?).checked_mul(1_000_000)?;
    let vf=i128::from(video.first_us).checked_mul(RATE)?;
    let vl=i128::from(video.last_pts_us).checked_mul(RATE)?;
    let ve=i128::from(video.end_us).checked_mul(RATE)?;
    if vf>vl || vl>=ve {return None;}
    let span=ve.checked_sub(vf)?;
    // An admitted VFR picture may remain visible for up to a full capture
    // interval after its PTS. Audio ending near that PTS can still leave a
    // large unproved tail. Use the same half-open interval as video proof.
    // A short startup clip must not accept a token overlap or audible lead
    // or tail longer than half the clip just because the edge budget is
    // larger than the entire clip. Count only the real intersecting samples:
    // PCM/AAC before or after the visible picture cannot pay for missing audio.
    let edge=(EDGE_US*RATE).min(span/2);
    let aac_tail=(AAC_EDGE_US*RATE).min(span/2);
    let overlap=end.min(ve).checked_sub(first.max(vf))?;
    (overlap>0 && overlap.checked_mul(2)? >= span
        && overlap>=span-edge
        && first>=vf-edge && first<=vf+edge
        && end>=ve-edge && end<=ve+aac_tail).then_some(())
}
#[cfg(target_os="linux")]
fn probe_replay_audio_coverage(probe:&Path,stage:&Path,video:ReplayVideoCoverage,current:&impl Fn()->bool)->Option<()>{
    if !current(){return None;}
    let stamp=TrimSourceStamp::read(stage).ok()?;
    let file=fs::File::open(stage).ok()?;
    let report=bounded_media_output_with_input(media_command(probe).args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-select_streams","a:0","-show_packets","-show_streams",
        "-show_entries","packet=stream_index,pts,duration,flags:packet_side_data=side_data_type,skip_samples,discard_padding:stream=index,codec_name,sample_rate,channels,time_base",
        "-of","json","-i","/proc/self/fd/0"]),Duration::from_secs(8),current,file.into(),512*1024)?;
    replay_aac_coverage(&report,video)?;
    (current()&&TrimSourceStamp::read(stage).ok()==Some(stamp)).then_some(())
}

// Manual clips can be arbitrarily long (not capped at 30s) and start as
// Matroska before optional MP4 stream-copy. Measure video duration strictly
// from decoded video packet timestamps rather than container format=duration,
// require MP4 video track metadata agreement, and prove AAC audio packet
// coverage when audio was authorized.
#[cfg(any(target_os = "linux", test))]
fn manual_output_video_coverage(text: &str, decoded_frames: u64) -> Option<ReplayVideoCoverage> {
    if decoded_frames == 0 {
        return None;
    }
    let head_slop = i64::try_from(MAX_CAPTURE_GAP_MS).ok()?.checked_mul(1000)? + 2;
    let mut origin = None;
    let mut packets = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('|');
        let kind = fields.next()?;
        let get = |key| {
            fields
                .clone()
                .filter_map(|f| f.split_once('='))
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value)
        };
        match kind {
            "format" => {
                if origin.replace(replay_timestamp_us(get("start_time")?)?).is_some() {
                    return None;
                }
            }
            "packet" => {
                let flags = get("flags")?;
                if flags.contains('C') || flags.contains('D') || (packets.is_empty() && !flags.starts_with('K')) {
                    return None;
                }
                let pts = replay_timestamp_us(get("pts_time")?)?;
                let duration = match get("duration_time") {
                    None | Some("N/A") => None,
                    Some(raw) => Some(replay_timestamp_us(raw)?),
                };
                if duration.is_some_and(|d| d <= 0) {
                    return None;
                }
                packets.push((pts, duration));
            }
            _ => return None,
        }
    }
    if u64::try_from(packets.len()).ok()? != decoded_frames {
        return None;
    }
    let first_key_pts = packets.first()?.0;
    packets.sort_unstable_by_key(|(pts, _)| *pts);
    if packets.first()?.0 != first_key_pts
        || packets
            .windows(2)
            .any(|pair| pair[1].0.checked_sub(pair[0].0).is_none_or(|gap| gap <= 0))
    {
        return None;
    }
    let origin = origin?;
    let first = first_key_pts.checked_sub(origin)?;
    if !(-2..=head_slop).contains(&first) {
        return None;
    }
    let &(last, last_duration) = packets.last()?;
    let duration = last_duration.filter(|&d| d > 0)?;
    let end_us = last.checked_add(duration)?;
    let visible = end_us.checked_sub(first_key_pts)?;
    if visible <= 0 {
        return None;
    }
    let duration_ms = u64::try_from(visible).ok()?.checked_add(500)? / 1000;
    if duration_ms == 0 || duration_ms > ClipTrimRangeMs::MAX_MS {
        return None;
    }
    Some(ReplayVideoCoverage {
        first_us: first_key_pts,
        last_pts_us: last,
        end_us,
        duration_ms,
    })
}

#[cfg(any(target_os = "linux", test))]
fn manual_mp4_metadata_valid(video_ms: u64, metadata_ms: u64) -> bool {
    video_ms > 0
        && metadata_ms > 0
        && video_ms <= ClipTrimRangeMs::MAX_MS
        && metadata_ms <= ClipTrimRangeMs::MAX_MS
        && video_ms.abs_diff(metadata_ms) <= REPLAY_TERMINAL_ROUNDING_US / 1000
}

#[cfg(any(target_os = "linux", test))]
fn manual_aac_coverage(text: &str, video: ReplayVideoCoverage) -> Option<()> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let [stream] = v.get("streams")?.as_array()?.as_slice() else {
        return None;
    };
    let time_base = stream.get("time_base")?.as_str()?;
    // Exact 48 kHz (MP4) reuses the sample-exact replay proof directly.
    if time_base != "1/1000" {
        return replay_aac_coverage(text, video);
    }
    // Matroska quantizes 1024-sample (21.333 ms) AAC frames onto 1 ms ticks.
    const AAC_SAMPLES: i64 = 1024;
    const EDGE_US: i128 = 40_000 + MAX_REPLAY_AAC_PREROLL_US as i128;
    const AAC_TAIL_US: i128 = MAX_REPLAY_AAC_PREROLL_US as i128 + 1_000;
    if stream.get("codec_name")?.as_str() != Some("aac")
        || stream.get("sample_rate")?.as_str() != Some("48000")
        || stream.get("channels")?.as_u64() != Some(2)
    {
        return None;
    }
    let index = stream.get("index")?.as_u64()?;
    let packets = v.get("packets")?.as_array()?;
    let mut prev_pts_ms = None::<i64>;
    let mut prev_end_ms = None::<i64>;
    let mut first_us = None::<i128>;
    let mut end_us = None::<i128>;
    for (i, p) in packets.iter().enumerate() {
        if p.get("stream_index")?.as_u64() != Some(index) {
            return None;
        }
        let flags = p.get("flags")?.as_str()?;
        if flags.contains('C') {
            return None;
        }
        let pts_ms = p.get("pts")?.as_i64()?;
        let dur_ms = p.get("duration")?.as_i64()?;
        if !(1..=22).contains(&dur_ms) {
            return None;
        }
        if prev_pts_ms.is_some_and(|prior| pts_ms <= prior)
            || prev_end_ms.is_some_and(|prior| pts_ms.abs_diff(prior) > 1)
        {
            return None;
        }
        let next_ms = pts_ms.checked_add(dur_ms)?;
        prev_pts_ms = Some(pts_ms);
        prev_end_ms = Some(next_ms);
        let (mut skip, mut discard) = (0i64, 0i64);
        if let Some(side) = p.get("side_data_list") {
            match side.as_array()?.as_slice() {
                [] => {}
                [data] if data.get("side_data_type")?.as_str() == Some("Skip Samples") => {
                    skip = i64::try_from(data.get("skip_samples")?.as_u64()?).ok()?;
                    discard = i64::try_from(data.get("discard_padding")?.as_u64()?).ok()?;
                }
                _ => return None,
            }
        }
        if skip.checked_add(discard)? > AAC_SAMPLES
            || (skip != 0 && i != 0)
            || (discard != 0 && i + 1 != packets.len())
        {
            return None;
        }
        let pts_u = i128::from(pts_ms).checked_mul(1_000)?;
        let next_u = i128::from(next_ms).checked_mul(1_000)?;
        let skip_u = (i128::from(skip) * 1_000_000 + 24_000) / 48_000;
        let discard_u = (i128::from(discard) * 1_000_000 + 24_000) / 48_000;
        let visible_start = pts_u.checked_add(skip_u)?;
        let visible_end = next_u.checked_sub(discard_u)?;
        if skip + discard == AAC_SAMPLES || visible_end <= visible_start {
            continue;
        }
        if flags.contains('D') {
            return None;
        }
        first_us.get_or_insert(visible_start);
        end_us = Some(visible_end);
    }
    let first = first_us?;
    let end = end_us?;
    let vf = i128::from(video.first_us);
    let vl = i128::from(video.last_pts_us);
    let ve = i128::from(video.end_us);
    if vf > vl || vl >= ve {
        return None;
    }
    let span = ve.checked_sub(vf)?;
    let edge = EDGE_US.min(span / 2);
    let aac_tail = AAC_TAIL_US.min(span / 2);
    let overlap = end.min(ve).checked_sub(first.max(vf))?;
    (overlap > 0
        && overlap.checked_mul(2)? >= span
        && overlap >= span - edge
        && first >= vf - edge
        && first <= vf + edge
        && end >= ve - edge
        && end <= ve + aac_tail)
        .then_some(())
}

#[cfg(any(target_os = "linux", test))]
fn verify_manual_video_and_audio(
    video_report: &str,
    decoded_frames: u64,
    mp4_metadata_ms: Option<u64>,
    audio_report: Option<&str>,
) -> Option<ReplayVideoCoverage> {
    let video = manual_output_video_coverage(video_report, decoded_frames)?;
    if let Some(metadata_ms) = mp4_metadata_ms
        && !manual_mp4_metadata_valid(video.duration_ms, metadata_ms)
    {
        return None;
    }
    if let Some(audio) = audio_report {
        manual_aac_coverage(audio, video)?;
    }
    Some(video)
}

#[cfg(target_os = "linux")]
fn probe_manual_clip_av(
    probe: &Path,
    stage: &Path,
    decoded_frames: u64,
    approx_ms: u64,
    expect_audio: bool,
    check_mp4_metadata: bool,
    current: &impl Fn() -> bool,
) -> Option<ReplayVideoCoverage> {
    if !current() {
        return None;
    }
    let stamp = TrimSourceStamp::read(stage).ok()?;
    let timeout = Duration::from_secs((approx_ms / 1000).clamp(8, 75));
    let video_file = fs::File::open(stage).ok()?;
    let video_report = bounded_media_output_with_input(
        media_command(probe).args([
            "-v", "error", "-protocol_whitelist", "file", "-format_whitelist", TRIM_FORMATS,
            "-select_streams", "v:0", "-show_packets",
            "-show_entries", "packet=pts_time,duration_time,flags:format=start_time",
            "-of", "compact=p=1:nk=0", "-i", "/proc/self/fd/0",
        ]),
        timeout,
        current,
        video_file.into(),
        16 * 1024 * 1024,
    )?;
    let mp4_metadata_ms = if check_mp4_metadata {
        Some(
            fs::File::open(stage)
                .ok()
                .and_then(|mut file| local::media_manager::clip_mp4_video_limit_ms(&mut file))?,
        )
    } else {
        None
    };
    let audio_report = if expect_audio {
        let audio_file = fs::File::open(stage).ok()?;
        Some(bounded_media_output_with_input(
            media_command(probe).args([
                "-v", "error", "-protocol_whitelist", "file", "-format_whitelist", TRIM_FORMATS,
                "-select_streams", "a:0", "-show_packets", "-show_streams",
                "-show_entries", "packet=stream_index,pts,duration,flags:packet_side_data=side_data_type,skip_samples,discard_padding:stream=index,codec_name,sample_rate,channels,time_base",
                "-of", "json", "-i", "/proc/self/fd/0",
            ]),
            timeout,
            current,
            audio_file.into(),
            16 * 1024 * 1024,
        )?)
    } else {
        None
    };
    let video = verify_manual_video_and_audio(
        &video_report,
        decoded_frames,
        mp4_metadata_ms,
        audio_report.as_deref(),
    )?;
    (current() && TrimSourceStamp::read(stage).ok() == Some(stamp)).then_some(video)
}
// FFprobe prints PTS and format start as decimal seconds. Parse their
// signed microsecond values without a floating-point or guessed origin.
#[cfg(any(target_os="linux",test))]
fn replay_timestamp_us(text:&str)->Option<i64>{
    let (negative,text)=if let Some(rest)=text.strip_prefix('-'){(true,rest)}
        else if let Some(rest)=text.strip_prefix('+'){(false,rest)}else{(false,text)};
    let (seconds,fraction)=text.split_once('.')?;
    if seconds.is_empty()||fraction.is_empty()||fraction.len()>6
        ||!seconds.bytes().all(|b|b.is_ascii_digit())||!fraction.bytes().all(|b|b.is_ascii_digit()){return None;}
    let magnitude=seconds.parse::<i64>().ok()?.checked_mul(1_000_000)?
        .checked_add(fraction.parse::<i64>().ok()?.checked_mul(10_i64.pow((6-fraction.len())as u32))?)?;
    if negative{magnitude.checked_neg()}else{Some(magnitude)}
}
// 48 kHz AAC initial padding is a single 1024-sample frame; allow its
// container timebase quantization (the measured TS value need not be 21ms).
#[cfg(any(target_os="linux",test))]
const MAX_REPLAY_AAC_PREROLL_US:i64=22_000;
#[cfg(any(target_os="linux",test))]
fn replay_first_video_preroll_us(text:&str)->Option<i64>{
    let value:serde_json::Value=serde_json::from_str(text).ok()?;
    let [packet]=value.get("packets")?.as_array()?.as_slice() else{return None;};
    let [stream]=value.get("streams")?.as_array()?.as_slice() else{return None;};
    if packet.get("stream_index")?.as_u64()?!=stream.get("index")?.as_u64()?{return None;}
    let flags=packet.get("flags")?.as_str()?;
    if !flags.starts_with('K')||flags.contains('C')||flags.contains('D'){return None;}
    let ticks=packet.get("pts")?.as_i64()?;
    let pts=replay_timestamp_us(packet.get("pts_time")?.as_str()?)?;
    let (num,den)=stream.get("time_base")?.as_str()?.split_once('/')?;
    let num=num.parse::<u32>().ok()?;let den=den.parse::<u32>().ok()?;
    if num==0||den==0{return None;}
    let den=i128::from(den);
    let exact=i128::from(ticks).checked_mul(i128::from(num))?.checked_mul(1_000_000)?;
    let printed=i128::from(pts).checked_mul(den)?;
    // pts_time is rounded to microseconds; reject a mismatched clock/tick
    // rather than derive the origin from DTS (the first key may have DTS -1).
    if exact.abs_diff(printed)>den as u128{return None;}
    let start=replay_timestamp_us(value.get("format")?.get("start_time")?.as_str()?)?;
    let delta=pts.checked_sub(start)?;
    (0..=MAX_REPLAY_AAC_PREROLL_US).contains(&delta).then_some(delta)
}
#[cfg(any(target_os="linux",test))]
fn replay_segment_alignment_us(text:&str,expected_audio:bool)->Option<i64>{
    let delta=replay_first_video_preroll_us(text)?;
    // Only a verified audio stream can explain an earlier container origin.
    (expected_audio||delta==0).then_some(delta)
}
#[cfg(target_os="linux")]
fn probe_replay_video_preroll(probe:&Path,snapshot:&Path,expected_audio:bool,current:&impl Fn()->bool)->Option<i64>{
    if !current()||!is_ring_segment_extension(snapshot){return None;}
    let stamp=TrimSourceStamp::read(snapshot).ok()?;
    // The packet limit is counted after v:0 selection, even when AAC has
    // earlier packets. Read only the first selected video packet, never
    // decode the segment or seek into the user's original/ring path.
    let text=bounded_media_output_while(media_command(probe).args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist",TRIM_FORMATS,"-select_streams","v:0","-read_intervals","%+#1",
        "-show_entries","packet=stream_index,pts,pts_time,dts_time,flags:stream=index,time_base:format=start_time",
        "-of","json","-i"]).arg(snapshot),Duration::from_secs(8),current)?;
    let delta=replay_segment_alignment_us(&text,expected_audio)?;
    (current()&&TrimSourceStamp::read(snapshot).ok()==Some(stamp)).then_some(delta)
}
// An unaligned VFR replay request may begin between two real source
// presentations. For an audio-bearing clip, start BOTH tracks at the first
// admitted video sample in that same frozen request, not the earlier logical
// cut that exposes audio with no corresponding picture. The excluded end,
// selection ticket, source frames, and maximum duration are unchanged.
// Silent exports retain their existing seek. Never move a cut to the next
// close, extend it past the press, or accept a token startup picture.
#[cfg(any(target_os="linux",test))]
fn replay_export_cut(source:&ReplaySourceCoverage,begin:u64,end:u64,
    first_segment_start:u64,expected_audio:bool)->Option<(u64,u64)>{
    let requested=end.checked_sub(begin)?;
    if requested==0 || requested>u64::from(DEFAULT_CLIP_DURATION_SECS)*1000{return None;}
    let first=*source.pts_ms.first()?;
    if !replay_pts_span_valid(&source.pts_ms,begin,end){return None;}
    let start=if expected_audio {
        let lead=first.checked_sub(begin)?;
        if lead>MAX_CAPTURE_GAP_MS || lead>requested/2{return None;}
        first
    } else {begin};
    let offset=start.checked_sub(first_segment_start)?;
    let duration=end.checked_sub(start)?;
    (duration>0).then_some((offset,duration))
}

#[cfg(any(target_os="linux",test))]
fn replay_shifted_us(base_ms:u64,delta:i64)->Option<u64>{
    let base=i64::try_from(base_ms).ok()?.checked_mul(1000)?;
    u64::try_from(base.checked_add(delta)?).ok()
}
#[cfg(any(target_os="linux",test))]
fn replay_concat_duration_us(span_ms:u64,here:i64,next:i64)->Option<u64>{
    if span_ms==0||!(0..=MAX_REPLAY_AAC_PREROLL_US).contains(&here)
        ||!(0..=MAX_REPLAY_AAC_PREROLL_US).contains(&next){return None;}
    replay_shifted_us(span_ms,here.checked_sub(next)?).filter(|&us|us>0)
}
#[cfg(any(target_os="linux",test))]
fn replay_microseconds_text(us:u64)->String{format!("{}.{:06}",us/1_000_000,us%1_000_000)}

#[cfg(any(target_os="linux",test))]
const REPLAY_MP4_VIDEO_ARGS: [&str; 10] = [
    "-pix_fmt", "yuv420p", "-fps_mode", "vfr", "-enc_time_base", "1:1000",
    // Keep the re-encoded decode and presentation timelines in the same
    // order. MOV demuxers can omit sample durations with reordered VFR
    // pictures, including the final picture we require for publication.
    "-bf", "0", "-movflags", "+faststart",
];

#[cfg(target_os="linux")]
fn export_live_tail(ffmpeg:&Path,probe:&Path,encoder:VideoEncoder,encoder_key:Option<ReplayEncoderKey>,mut read:ReplayReadLease,
    directory:Arc<tempfile::TempDir>,root:&Path,target:&Path,permit:&PublicationPermit,scope:&RecordingScope,job_id:u64,
    quota:&PublicationQuota,expected_audio:bool)
->Result<PublishedClip,&'static str>{
    use std::io::Write;
    if target.parent()!=Some(root)||!is_supported_clip_extension(target){return Err("Invalid replay destination");}
    // Retain only the clock stamp, not a stale ring reference/pin, after the
    // exact source fragments have been copied for the authorized export.
    #[cfg(target_arch = "aarch64")]
    let source_wake = read.ledger.state.lock().ok().and_then(|state| state.capture_wake);
    let wake_current = || {
        #[cfg(target_arch = "aarch64")]
        { source_wake.map_or(cfg!(test), |wake| wake.ensure_current().is_ok()) }
        #[cfg(not(target_arch = "aarch64"))]
        { true }
    };
    let current=||permit.valid() && wake_current();
    // Copy only the small source-owned inventory cell, not the ring/pin.
    let software_inventory=Arc::clone(&read.ledger.software_inventory);
    if !current() || !scope.valid() || job_id==0{return Err("Recording publication authorization revoked");}
    let Some(coverage)=read.coverage.take() else{return Err("Replay source coverage unavailable");};
    let selected = match read.wait_closed_while(&current) {
        Ok(segments) => segments,
        Err(reason) => return Err(reason),
    };
    if !current(){return Err("Recording publication authorization revoked");}
    let Some(last) = selected.last() else { return Err("No closed replay fragments"); };
    // The read still pins the fragment; reserve before copying, probing or
    // muxing. Distinct pending cuts that close in the same fragment race here.
    let mut segment_save = match ReplaySegmentSave::claim(&read.ledger, last.seq) {
        Ok(save) => save,
        Err(reason) => return Err(reason),
    };
    if let Err(error) = ensure_safe_directory(root) {
        return Err(recording_io_reason(error, "Invalid replay directory"));
    }
    let work = match new_replay_staging_dir(root) {
        Ok(dir) => dir,
        Err(error) => return Err(recording_io_reason(error, "Cannot create a private export directory")),
    };
    let result = complete_replay_staging(work, &mut segment_save, |work| {
        if !current(){return Err("Recording publication authorization revoked");}
        let used=saved_recording_usage(root).map_err(|e|recording_io_reason(e,"Recording quota unavailable"))?.saved_bytes;
        quota.check(used,1)?; // early worker hint only; final size is authoritative
        let begin=read.begin;let end=read.end;
        let length=end.checked_sub(begin).ok_or("Invalid replay interval")?;
        let first_segment_start=selected.first().ok_or("No closed replay fragments")?.start_ms;
        let (offset,export_length)=replay_export_cut(&coverage,begin,end,first_segment_start,expected_audio)
            .ok_or("Invalid replay start")?;
        let mut snapshots=Vec::new();
        for seg in &selected{
            if !current(){return Err("Recording publication authorization revoked");}
            if TrimSourceStamp::read(&seg.path)?!=seg.stamp{return Err("Replay closed fragment changed");}
            let snap=snapshot_ring_segment(&seg.path,directory.path(),work)?;
            if TrimSourceStamp::read(&seg.path)?!=seg.stamp{return Err("Replay closed fragment changed");}
            snapshots.push(snap);
        }
        // Freeze all source bytes before releasing pins, then do slow probes
        // and encode on the private copies. No ring access after this point.
        drop(read);drop(directory);
        let list=work.join("segments.txt");let mut file=fs::File::create_new(&list).map_err(|e| recording_io_reason(e, "Failed to prepare replay"))?;
        let mut prerolls=Vec::with_capacity(selected.len());
        for (seg,snap) in selected.iter().zip(&snapshots){
            if !current(){return Err("Recording publication authorization revoked");}
            let has_audio=encoded_game_audio(probe,snap,&current).ok_or("Replay audio layout could not be verified")?;
            if has_audio!=expected_audio{return Err("Replay changed audio layout");}
            if !current(){return Err("Recording publication authorization revoked");}
            let duration=measured_container_duration_while(probe,snap,&current).ok_or("Replay segment duration unavailable")?;
            let interval=seg.end_ms.checked_sub(seg.start_ms).ok_or("Invalid segment timestamp")?;
            if duration.abs_diff(interval)>250{return Err("Replay segment duration disagrees with encoder close receipt");}
            if !is_ring_segment_extension(snap.as_path()){return Err("Invalid replay segment");}
            // The first selected video packet must attest a clean keyframe
            // in every fragment, including fragments with no audio track.
            let delta=probe_replay_video_preroll(probe,snap,expected_audio,&current)
                .ok_or("Replay video start or AAC preroll unavailable")?;
            prerolls.push(delta);
        }
        for (index,(seg,snap)) in selected.iter().zip(&snapshots).enumerate(){
            if !current(){return Err("Recording publication authorization revoked");}
            let name=snap.file_name().and_then(OsStr::to_str).ok_or("Invalid replay segment")?;
            let interval=seg.end_ms.checked_sub(seg.start_ms).ok_or("Invalid segment timestamp")?;
            // Concat starts each file at the container's earliest stream, not
            // necessarily its first video PTS. Align consecutive first video
            // timestamps to the proved closed interval by telescoping d_i.
            let span=match selected.get(index+1){
                Some(next)=>next.start_ms.checked_sub(seg.start_ms).ok_or("Invalid segment timestamp")?,
                None=>interval,
            };
            let here=*prerolls.get(index).ok_or("Replay timing unavailable")?;
            let next=prerolls.get(index+1).copied().unwrap_or(0);
            let us=replay_concat_duration_us(span,here,next).ok_or("Invalid replay concat duration")?;
            writeln!(file,"file '{}'\nduration {}",name,replay_microseconds_text(us)).map_err(|e| recording_io_reason(e, "Failed to prepare replay"))?;
        }
        file.sync_all().map_err(|e| recording_io_reason(e, "Failed to prepare replay"))?;
        if !current(){return Err("Recording publication authorization revoked");}
        // Every required byte is now frozen in a private independent directory.
        // Capture and quota pruning continue while we encode and verify.
        let stage=work.join("tail.mp4");
        let offset=replay_microseconds_text(replay_shifted_us(offset,*prerolls.first().ok_or("Replay timing unavailable")?)
            .ok_or("Invalid replay start")?);
        let duration=format!("{}.{:03}",export_length/1000,export_length%1000);
        let export_encoder=if encoder==VideoEncoder::V4l2{
            #[cfg(target_arch = "aarch64")]
            {
                let key = encoder_key.as_ref();
                if key.is_some_and(|key| !key.still_current(ffmpeg)) {
                    return Err("FFmpeg changed during replay support check");
                }
                let candidate = software_inventory.select(key, &current,
                    || screencopy::probe_software_encoder(ffmpeg, &current))
                    .ok_or("No independent software encoder for replay")?;
                if key.is_some_and(|key| !key.still_current(ffmpeg)) {
                    software_inventory.invalidate(key);
                    return Err("FFmpeg changed during replay support check");
                }
                candidate
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                return Err("No independent software encoder for replay");
            }
        }else{encoder};
        // Avoid competing for the sole native hardware encoder; explicit failure
        // is preferable to interrupting capture or restarting to save a clip.
        permit.advance_save_job(SaveJobPhase::WritingClip);
        let mut cmd=media_command(ffmpeg);
        cmd.args(["-nostdin","-n","-v","error","-xerror","-protocol_whitelist","file","-f","concat","-safe","1","-i"]).arg(&list)
            // Keep the native millisecond PTS grid, not the TS header's nominal
            // rate, so distinct VFR presentations do not quantize to one tick.
            .args(["-ss",&offset,"-t",&duration,"-map","0:v:0"])
            .args(scoped_clip_audio_map(expected_audio));
        if expected_audio { cmd.args(["-c:a","aac"]); }
        cmd.args(["-c:v",export_encoder.name()])
            .args(REPLAY_MP4_VIDEO_ARGS).args(["-f","mp4"]);
        bounded_replay_encode(&mut cmd,work,Duration::from_secs((length/1000).saturating_mul(4).clamp(30,240)),
            &current,tempfile::tempfile).map_err(ReplayEncodeFailure::reason)?;
        if !current(){return Err("Recording publication authorization revoked");}
        if encoder_key.as_ref().is_some_and(|key| !key.still_current(ffmpeg)) {
            return Err("FFmpeg changed during replay export");
        }
        permit.advance_save_job(SaveJobPhase::VerifyingClip);
        let stamp=TrimSourceStamp::read(&stage)?;
        let decoded=verify_video_decode(ffmpeg,probe,&stage,&current,true);
        if !current(){return Err("Recording publication authorization revoked");}
        let (mux_duration,decoded_frames)=decoded.ok_or("Replay output could not be decoded")?;
        if !tail_output_duration_ok(mux_duration,export_length){return Err("Replay mux duration differs from requested captured interval");}
        let coverage=probe_replay_video_duration(probe,&stage,begin..end,export_length,decoded_frames,coverage,selected.len(),&current);
        if !current(){return Err("Recording publication authorization revoked");}
        let video=coverage.ok_or("Replay video does not cover the requested captured interval")?;
        let measured=video.duration_ms;
        if !current(){return Err("Recording publication authorization revoked");}
        // The actual decoded interval and the MP4's own video-track metadata
        // must agree before the asset can become visible. Otherwise the Media
        // trim/presentation limit could disagree with the verified save.
        let metadata_ms=fs::File::open(&stage).ok()
            .and_then(|mut file|local::media_manager::clip_mp4_video_limit_ms(&mut file))
            .ok_or("Replay MP4 video presentation bound unavailable")?;
        if !current(){return Err("Recording publication authorization revoked");}
        if !replay_metadata_duration_valid(begin,end,measured,metadata_ms) {
            // A changed stage is not proof that the same video's durations differ.
            if TrimSourceStamp::read(&stage)?!=stamp{return Err("Replay staging file changed during verification");}
            return Err(REPLAY_PRESENTATION_MISMATCH);
        }
        let audio_ok=encoded_game_audio(probe,&stage,&current)==Some(expected_audio)
            && (!expected_audio||probe_replay_audio_coverage(probe,&stage,video,&current).is_some());
        if !current(){return Err("Recording publication authorization revoked");}
        if !audio_ok{return Err("Replay audio did not survive export");}
        fs::File::open(&stage).and_then(|f|f.sync_all()).map_err(|e| recording_io_reason(e, "Replay writeback failed"))?;
        if TrimSourceStamp::read(&stage)?!=stamp{return Err("Replay staging file changed during verification");}
        if encoder_key.as_ref().is_some_and(|key| !key.still_current(ffmpeg)) {
            return Err("FFmpeg changed during replay verification");
        }
        quota.publish(root,&stage,stamp,target,permit,|| {
            if !wake_current() || !permit.not_expired() || !scope.valid() || job_id==0{
                return Err("Recording publication authorization revoked");
            }
            Ok(())
        },||{
            if !wake_current(){return Err("Replay source crossed suspend or wake generation");}
            publish_finished_clip(root,&stage,stamp,target,measured,scope,job_id,permit)
        })
    });
    // A failed/aborted export must not keep an unusable cached hint.
    if result.is_err() { software_inventory.invalidate(encoder_key.as_ref()); }
    result
}

/// A cold scan accepts an unlinked stage only inside an owner-private work
/// directory. Request that mode at mkdir, not afterwards or via process umask.
#[cfg(target_os = "linux")]
fn new_replay_staging_dir(root: &Path) -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .prefix(".replay-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(root)
}

#[cfg(target_os="linux")]
fn complete_replay_staging(
    work: tempfile::TempDir,
    segment_save: &mut ReplaySegmentSave,
    export: impl FnOnce(&Path) -> Result<PublishedClip, &'static str>,
) -> Result<PublishedClip, &'static str> {
    let result = export(work.path());
    // A successful link consumes the segment even when index or directory
    // writeback fails. The exact linked file and its recovery note belong
    // to publication, not to this private workspace.
    if result.is_ok() { segment_save.mark_linked(); }
    // Early failures never write a cold witness. A returned publication
    // refusal attempts to retire its journal, not to promote a recoverable
    // interruption. A crash after persisting a validated
    // witness still leaves it and its stage for cold review: this destructor
    // does not run on process interruption. Copied fragments and unverified
    // output alone do not justify retaining private bytes on ordinary failure.
    drop(work);
    result
}

#[cfg(target_os="linux")]
#[derive(Debug)]
struct PublishedClip {
    path: PathBuf,
    duration_ms: u64,
    linked_stamp: Option<TrimSourceStamp>,
    index_result: Result<(), &'static str>,
}

#[cfg(target_os="linux")]
const UNCONFIRMED_INDEX: &str = "Recording asset index could not be committed; decoded file retained";

/// A successful link consumes the replay segment even if durability or indexing fails.
/// Keep its exact post-link identity; a filename alone is not recovery evidence.
#[cfg(target_os="linux")]
fn finish_linked_clip(target:&Path, decoded:TrimSourceStamp, duration_ms:u64,
    sync_root:impl FnOnce()->io::Result<()>, release_private_link:impl FnOnce()->bool,
    index:impl FnOnce(TrimSourceStamp)->io::Result<()>) -> PublishedClip {
    let linked=|| TrimSourceStamp::read(target).ok().filter(|now|
        now.same_file(decoded) && now.len==decoded.len && now.modified==decoded.modified);
    let durable=linked().ok_or("Recording publication source or destination changed")
        .and_then(|_|sync_root().map_err(|e|recording_io_reason(e,"Recording directory writeback failed")));
    // The verified source name remains in place through the directory barrier.
    // Existing private-stage cleanup can change ctime, so sample the final identity after it.
    let unlinked=release_private_link();
    let linked_stamp=linked();
    let index_result=durable.and_then(|()|match (linked_stamp, unlinked) {
        (None, _) => Err("Recording publication source or destination changed"),
        (Some(_), false) => Err(UNCONFIRMED_INDEX),
        (Some(stamp), true) => index(stamp).map_err(|e|recording_io_reason(e,UNCONFIRMED_INDEX)),
    });
    PublishedClip { path:target.to_owned(), duration_ms, linked_stamp, index_result }
}

#[cfg(target_os="linux")]
fn publish_finished_clip(root:&Path,stage:&Path,stamp:TrimSourceStamp,target:&Path,ms:u64,scope:&RecordingScope,job:u64,permit:&PublicationPermit)
    ->Result<PublishedClip,&'static str>{
    if !scope.valid() || job==0 || ms==0 || TrimSourceStamp::read(stage)?!=stamp || !permit.not_expired() {
        return Err("Recording publication authorization or staged file changed");
    }
    // Never delete a final destination. Once link succeeds the file exists
    // and occupies the shared quota, irrespective of manifest or cleanup.
    let root_witness = publication_root(root)?;
    // Only this original one-shot authorized save may record a cold preview
    // witness. Failure to write the advisory note cannot counterfeit a save.
    let wrote_note = recovery::persist_note(root, stage, stamp, target, scope, job, ms).is_ok();
    let prelink = (|| -> Result<(), &'static str> {
        if !permit.not_expired() || TrimSourceStamp::read(stage)? != stamp {
            return Err("Recording publication authorization or staged file changed");
        }
        validate_publication_stage(root, &root_witness, stage, stamp, target)?;
        fs::hard_link(stage, target)
            .map_err(|e| recording_io_reason(e, "Could not publish clip without overwriting media"))?;
        Ok(())
    })();
    if let Err(reason) = prelink {
        if wrote_note {
            let _ = recovery::retire_note(root, scope.account, job);
        }
        return Err(reason);
    }
    // The manifest lives in a different directory. Its fsync does not commit
    // the new media name in the recording root, especially if the index existed.
    Ok(finish_linked_clip(target,stamp,ms,|| {
        use std::os::unix::fs::MetadataExt;
        let dir=fs::File::open(root)?;
        let meta=dir.metadata()?;
        if (meta.dev(),meta.ino())!=root_witness.device_inode {
            return Err(io::ErrorKind::InvalidData.into());
        }
        dir.sync_all()
    },||fs::remove_file(stage).is_ok(), // existing private staging-link cleanup only
        |linked|persist_published_asset_stamped(root,scope,job,target,ms,Some(linked)).map(|_|())))
}

#[cfg(target_os="linux")]
fn checked_saved_result(clip:PublishedClip,scope:Option<&RecordingScope>,job:u64)
    ->(Result<Option<PathBuf>,&'static str>,Option<u64>,Option<PathBuf>){
    let Some(linked)=clip.linked_stamp.filter(|stamp|TrimSourceStamp::read(&clip.path).ok()==Some(*stamp)) else {
        // Keep a specific storage error, but never describe a missing/changed file as retained.
        let reason=clip.index_result.err().filter(|reason|*reason!=UNCONFIRMED_INDEX)
            .unwrap_or("Recording publication source or destination changed");
        return (Err(reason),None,None);
    };
    let indexed=clip.index_result.is_ok() && scope.is_some_and(|scope|
        clip.path.parent().and_then(|root|read_published_asset(root,scope.account,job))
            .is_some_and(|asset|&asset.scope==scope&&asset.job_id==job&&asset.path==clip.path
                &&asset.duration_ms==clip.duration_ms&&asset.stamp==linked));
    if indexed {
        if let (Some(scope), Some(root)) = (scope, clip.path.parent()) {
            let _ = recovery::retire_note(root, scope.account, job);
        }
        (Ok(Some(clip.path)),Some(clip.duration_ms),None)
    } else {(Err(clip.index_result.err().unwrap_or(UNCONFIRMED_INDEX)),None,Some(clip.path))}
}
#[cfg(all(test,target_os="linux"))]
fn finalize_manual_recording_worker(
    child:Option<Capture>,staging:Option<PathBuf>,output:Option<PathBuf>,recordings_dir:Option<PathBuf>,max_bytes:u64,ffmpeg:Option<PathBuf>,
)->Result<(PathBuf,u64),&'static str>{
    let quota=recordings_dir.as_ref().map(|root|PublicationQuota::new(root.clone(),Arc::new(AtomicU64::new(max_bytes)),max_bytes,u64::MAX));
    finalize_manual_recording_with_permit(child,staging,output,recordings_dir,ffmpeg,&PublicationPermit::new(),None,0,quota,None)
        .map(|clip|(clip.path,clip.duration_ms))
}
#[cfg(target_os = "linux")]
fn finalize_manual_recording_with_permit(
    mut child:Option<Capture>,staging:Option<PathBuf>,output:Option<PathBuf>,
    recordings_dir:Option<PathBuf>,ffmpeg:Option<PathBuf>,
    permit:&PublicationPermit,scope:Option<&RecordingScope>,job_id:u64,quota:Option<PublicationQuota>,
    close_observer: Option<std::sync::mpsc::SyncSender<u64>>,
)->Result<PublishedClip,&'static str>{
    struct RetirePcmTail<'a>(&'a PublicationPermit);
    impl Drop for RetirePcmTail<'_> {
        fn drop(&mut self) {
            if let Some(gate) = &self.0.5 { gate.retire(); }
        }
    }
    permit.advance_save_job(SaveJobPhase::ClosingSource);
    let receipt = {
        let _retire_tail = RetirePcmTail(permit);
        child.as_mut().ok_or("Recording produced no video data")?.close_manual()?
    };
    record_explicit_manual_close(close_observer, receipt, permit, scope, job_id);
    publish_closed_manual(receipt,staging,output,recordings_dir,ffmpeg,permit,scope,job_id,None,quota)
}
#[cfg(target_os="linux")]
fn publish_closed_manual(receipt:ManualCaptureReceipt,staging:Option<PathBuf>,output:Option<PathBuf>,
    recordings_dir:Option<PathBuf>,ffmpeg:Option<PathBuf>,permit:&PublicationPermit,
    scope:Option<&RecordingScope>,job_id:u64,frozen_stamp:Option<TrimSourceStamp>,quota:Option<PublicationQuota>,
)->Result<PublishedClip,&'static str>{
    if !permit.valid(){return Err("Recording publication authorization revoked");}
    let (Some(part),Some(out),Some(root))=(staging,output,recordings_dir) else{return Err("Recording produced no video data");};
    if !is_valid_non_empty_file(&part){return Err("Recording produced no video data");}
    if out.parent()!=Some(root.as_path())||!is_supported_clip_extension(&out){return Err("Invalid recording destination");}
    let ffmpeg=ffmpeg.ok_or("Recording verification requires ffmpeg")?;
    let probe=find_executable_in_path("ffprobe").ok_or("Recording verification requires ffprobe")?;
    let scope=scope.filter(|scope|scope.valid()&&job_id!=0).ok_or("Recording publication authorization unavailable")?;
    let quota=quota.ok_or("Recording quota unavailable")?;
    let stamp=TrimSourceStamp::read(&part)?;
    if frozen_stamp.is_some_and(|frozen|frozen!=stamp){return Err("Sealed recording source changed");}
    if stamp.len>quota.admitted_clip{return Err("Recording exceeded its authorized budget");}
    let source_current=|| {
        if !permit.not_expired() || TrimSourceStamp::read(&part)?!=stamp
            || !scope.valid() || job_id==0 {return Err("Recording publication authorization or source changed");}
        Ok(())
    };
    // Both the direct stop and the sealed cover worker carry the same
    // completed native write count. A partial decode cannot be a fallback.
    permit.advance_save_job(SaveJobPhase::PreparingSource);
    let current=||permit.valid();
    let decoded=verify_video_decode(&ffmpeg,&probe,&part,&current,true);
    if !current(){return Err("Recording publication authorization revoked");}
    source_current()?;
    let (raw_probe_ms,raw_frames)=receipt.checked_source_decode(decoded)?;
    let observed_audio=observed_game_audio(&probe,&part,&current);
    if !current(){return Err("Recording publication authorization revoked");}
    source_current()?;
    let source_audio=receipt.checked_source_audio(observed_audio)?;
    let raw_video=probe_manual_clip_av(&probe,&part,raw_frames,raw_probe_ms,receipt.audio,false,&current)
        .ok_or("Recording source audio/video timeline could not be verified")?;
    let raw_ms=raw_video.duration_ms;
    let work=tempfile::Builder::new().prefix(".capture-export-").tempdir_in(&root)
        .map_err(|e| recording_io_reason(e, "Cannot create a private export directory"))?;
    let tmp=work.path().join("remux.mp4");
    permit.advance_save_job(SaveJobPhase::WritingClip);
    let remux=bounded_media_output_while(media_command(&ffmpeg)
        .args(["-nostdin","-n","-v","error","-protocol_whitelist","file","-f","matroska","-i"]).arg(&part)
        .args(["-map","0:v:0"]).args(scoped_clip_audio_map(receipt.audio))
        .args(["-c","copy","-movflags","+faststart"]).arg(&tmp),Duration::from_secs((raw_ms/1000+15).clamp(30,240)),&current).is_some();
    if TrimSourceStamp::read(&part)?!=stamp{return Err("Recording source changed during export");}
    if !current(){return Err("Recording publication authorization revoked");}
    permit.advance_save_job(SaveJobPhase::VerifyingClip);
    if remux && encoded_game_audio(&probe,&tmp,&current)==Some(source_audio)
        && let Some((mp4_probe_ms,frames))=verify_video_decode(&ffmpeg,&probe,&tmp,&current,true)
        && let Some(mp4_video)=probe_manual_clip_av(&probe,&tmp,frames,mp4_probe_ms,receipt.audio,true,&current)
        && receipt.accepts_remux((raw_ms,raw_frames),(mp4_video.duration_ms,frames))
        && fs::File::open(&tmp).and_then(|f|f.sync_all()).is_ok(){
        let candidate=TrimSourceStamp::read(&tmp)?;
        return quota.publish(&root,&tmp,candidate,&out,permit,source_current,
            ||publish_finished_clip(&root,&tmp,candidate,&out,mp4_video.duration_ms,scope,job_id,permit));
    }
    // Reclaim any partial/rejected remux bytes before attempting the MKV fallback.
    drop(work);
    if !current(){return Err("Recording publication authorization revoked");}
    // Preserve only a decoded complete raw Matroska source, never overwrite
    // either existing destination. On dual failure caller pins private source.
    let fallback=out.with_extension("mkv");
    if TrimSourceStamp::read(&part)?!=stamp{return Err("Recording source changed during export");}
    fs::File::open(&part).and_then(|f|f.sync_all()).map_err(|e| recording_io_reason(e, "Recording writeback failed"))?;
    quota.publish(&root,&part,stamp,&fallback,permit,source_current,
        ||publish_finished_clip(&root,&part,stamp,&fallback,raw_ms,scope,job_id,permit))
}

/// Only a complete checked container is published. All snapshots, lists and partial
/// mux output live on the destination volume and are removed together on every return.
#[cfg(test)]
fn publish_replay_in(
    root: &Path, target: &Path, duration_secs: u32,
    render: impl FnOnce(&Path, &Path) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if target.parent() != Some(root) || !is_supported_clip_extension(target) || duration_secs == 0 {
        return Err("Invalid replay destination");
    }
    ensure_safe_directory(root).map_err(|_| "Invalid replay directory")?;
    let work = tempfile::Builder::new().prefix(".replay-").tempdir_in(root)
        .map_err(|_| "Cannot create a private export directory")?;
    let stage = work.path().join("replay.mp4");
    render(work.path(), &stage)?;
    let measured = fs::File::open(&stage).ok().and_then(|mut f| {
        staged_mp4_ready(&mut f).then(|| local::media_manager::clip_duration_secs(&mut f)).flatten()
    }).filter(|secs| *secs > 0);
    let Some(measured_secs) = measured else {
        tracing::warn!(codec = "stream-copy", requested_duration_secs = duration_secs,
            "replay has no complete playable container or measurable duration");
        return Err("Replay output has no valid video data or duration");
    };
    // Stream-copy may start at the preceding keyframe. Report actual vs requested
    // rather than falsely claiming an exact cut or silently transcoding.
    tracing::debug!(codec = "stream-copy", requested_duration_secs = duration_secs,
        measured_duration_secs = measured_secs, "validated replay clip");
    fs::hard_link(stage, target).map_err(|_| "Could not publish clip without overwriting media")
}

fn snapshot_ring_segment(seg: &Path, ring_dir: &Path, work: &Path) -> Result<PathBuf, &'static str> {
    if seg.parent() != Some(ring_dir) || !is_ring_segment_extension(seg) { return Err("Invalid replay segment"); }
    let before = TrimSourceStamp::read(seg)?;
    let mut opt = fs::OpenOptions::new();
    opt.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut source = opt.open(seg).map_err(|_| "Replay segment expired during export")?;
    let matches_stamp=|m:fs::Metadata|{
        if !m.is_file()||m.len()!=before.len||m.modified().ok()!=Some(before.modified){return false;}
        #[cfg(unix)] {use std::os::unix::fs::MetadataExt;(m.dev(),m.ino(),m.ctime(),m.ctime_nsec())==before.unix}
        #[cfg(not(unix))] {true}
    };
    if !source.metadata().is_ok_and(|m|matches_stamp(m)) {
        return Err("Replay segment expired during export");
    }
    // Cap the copy at the size actually observed. An active or replaced fragment
    // must never extend an export or mix two turns of a wrapping segment name.
    use std::io::Read;
    let path = work.join(seg.file_name().ok_or("Invalid replay segment")?);
    let mut dest = fs::File::create_new(&path).map_err(|e| recording_io_reason(e, "Failed to prepare replay"))?;
    let copied = io::copy(&mut (&mut source).take(before.len), &mut dest)
        .map_err(|e| recording_io_reason(e, "Replay segment expired during export"))?;
    if copied != before.len || !source.metadata().is_ok_and(|m|matches_stamp(m)) || TrimSourceStamp::read(seg)? != before {
        return Err("Replay segment expired during export");
    }
    dest.sync_all().map_err(|e| recording_io_reason(e, "Could not freeze replay segment"))?;
    Ok(path)
}

#[cfg(test)]
fn export_recent_clip_worker(
    ffmpeg: &Path, sources: &[PathBuf], duration_secs: u32, recordings_dir: &Path,
    out_path: &Path, max_bytes: u64,
) -> Result<PathBuf, &'static str> {
    use std::io::Write;
    use std::process::Stdio;
    if sources.is_empty() { return Err("Invalid replay destination"); }
    publish_replay_in(recordings_dir, out_path, duration_secs, |work, stage| {
        let ring_root = recordings_dir.join(RING_SUBDIR_NAME);
        let parent = sources[0].parent().ok_or("Invalid replay segments")?;
        let input = if parent.parent() == Some(ring_root.as_path()) {
            let mut snapshots = sources.iter().map(|seg| snapshot_ring_segment(seg, parent, work))
                .collect::<Result<Vec<_>, _>>()?;
            if snapshots.len() == 1 {
                snapshots.pop().ok_or("Invalid replay segments")?
            } else {
                let mut list = tempfile::NamedTempFile::new_in(work).map_err(|_| "Failed to prepare replay")?;
                for seg in snapshots {
                    // Only the strict ring_<digits>_<digits>.ts basenames passed validation.
                    let name = seg.file_name().and_then(OsStr::to_str).ok_or("Invalid replay segment")?;
                    writeln!(list, "file '{}'", name).map_err(|_| "Failed to prepare replay")?;
                }
                list.flush().map_err(|_| "Failed to prepare replay")?;
                let joined = work.join("merged.mp4");
                mux_output(media_command(ffmpeg)
                    .args(["-nostdin", "-n", "-v", "error", "-protocol_whitelist", "file",
                        "-f", "concat", "-safe", "1", "-i"]).arg(list.path())
                    .args(["-c", "copy", "-movflags", "+faststart"]).arg(&joined)
                    .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()),
                    "merge-ring", duration_secs).ok_or("Failed to merge replay segments")?;
                joined
            }
        } else if sources.len() == 1 {
            // The caller holds the active manual capture's private directory lease.
            validate_clip_file(&sources[0], true)?
        } else {
            return Err("Invalid replay directory");
        };
        mux_output(media_command(ffmpeg)
            .args(["-nostdin", "-n", "-v", "error", "-protocol_whitelist", "file", "-format_whitelist",
                TRIM_FORMATS, "-sseof", &format!("-{duration_secs}"), "-i"]).arg(input)
            .args(["-map", "0:v:0", "-map", "0:a?", "-c", "copy", "-movflags", "+faststart"]).arg(stage)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()),
            "export-ring", duration_secs).ok_or("Failed to export recent clip")?;
        Ok(())
    })?;
    // A published replay is not disposable ring data. Never prune saved media here.
    let _ = max_bytes;
    if !is_valid_non_empty_file(out_path) { return Err("Exported clip could not be confirmed"); }
    Ok(out_path.to_path_buf())
}

#[cfg(any(target_os = "linux", test))]
fn read_closed_segment_stamp(path: &Path) -> io::Result<Option<TrimSourceStamp>> {
    // Propagate real volume errors (missing/unmounted, read-only,
    // permission denied, EIO) before reporting integrity failure.
    let _ = fs::symlink_metadata(path)?;
    Ok(TrimSourceStamp::read(path).ok())
}

// The directory lease in spawn_ring_pruner keeps this source's private root
// alive, and close sequence numbers are never reused within a ledger. Move
// one eligible receipt out of the readable deque before touching the disk:
// pre-existing readers prevent selection, later readers can pin the entire
// remaining suffix without waiting for stat/unlink or borrowing its victim.
#[cfg(any(target_os = "linux", test))]
impl ReplayLedger {
    fn prune_closed_with(
        &self, mut used: u64, count_limit: usize, budget: u64, stopped: impl Fn() -> bool,
        mut stamp: impl FnMut(&Path) -> io::Result<Option<TrimSourceStamp>>,
        mut unlink: impl FnMut(&Path) -> io::Result<()>,
    ) -> io::Result<usize> {
        const CHANGED: &str = "closed segment changed";
        const PINNED: &str = "replay capacity reached with pinned or active segments";
        let window = (count_limit.saturating_sub(1) as u64)
            .saturating_mul(u64::from(LIVE_SEGMENT_SECS) * 1000);
        let mut removed = 0;
        let mut pass = None;
        loop {
            let segment = {
                let mut state = self.state.lock().map_err(|_| io::Error::other("replay ledger unavailable"))?;
                if state.error.is_some() { return Err(io::Error::other("invalid replay close receipts")); }
                // The usage scan did not count future closes. Keep the same
                // bounded pass the original locked deque supplied; do not
                // credit a newly appended receipt against an older quota.
                let (initial_count, sequence_limit, floor) = *pass.get_or_insert_with(|| (
                    state.closed.len(), state.next_seq, state.last_end.unwrap_or_default().saturating_sub(window),
                ));
                let eligible = state.closed.front().is_some_and(|first| {
                    first.seq < sequence_limit && (used > budget
                        || initial_count.saturating_sub(removed) > count_limit || first.end_ms <= floor)
                });
                if !eligible || state.readers != 0 || state.pruning.is_some()
                    || !state.live_projection() || stopped()
                {
                    return if used > budget { Err(io::Error::other(PINNED)) } else { Ok(removed) };
                }
                let segment = state.closed.front().expect("eligible oldest closed receipt");
                let owned = self.root.join(format!("{}{:06}.ts", self.prefix, segment.seq));
                if segment.path != owned { return Err(io::Error::other("foreign closed segment")); }
                let segment = state.closed.pop_front().expect("checked front under lock");
                state.pruning = Some((segment.seq, segment.stamp));
                segment
            };

            // Neither filesystem call holds state. Never unlink an unverified
            // receipt, even when a stop raced this pass. A stop during stat
            // restores the reservation rather than consuming it. An unlink
            // already in flight can finish only against this old, private
            // directory, not a replacement ring or a newly admitted reader.
            let result = match stamp(&segment.path) {
                Err(error) => Err(error),
                Ok(found) if found != Some(segment.stamp) => Err(io::Error::other(CHANGED)),
                Ok(_) if stopped() || self.stop_committed.get().is_some() => Ok(false),
                Ok(_) => unlink(&segment.path).map(|()| true),
            };
            let mut state = self.state.lock().map_err(|_| io::Error::other("replay ledger unavailable"))?;
            if state.pruning != Some((segment.seq, segment.stamp)) {
                return Err(io::Error::other("replay eviction reservation changed"));
            }
            state.pruning = None;
            match result {
                Ok(true) => {
                    state.saved_replay_segments.remove(&segment.seq);
                    used = used.saturating_sub(segment.stamp.len);
                    removed += 1;
                }
                Ok(false) => {
                    state.closed.push_front(segment);
                    return if used > budget { Err(io::Error::other(PINNED)) } else { Ok(removed) };
                }
                Err(error) => {
                    // Do not re-expose a changed/unverified receipt. Fence
                    // pending readers before handing the fault to the worker.
                    state.error.get_or_insert(recording_volume_error(&error)
                        .unwrap_or("Replay stopped: storage quota or segment integrity error"));
                    state.ended = true;
                    self.changed.notify_all();
                    return Err(error);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn_ring_pruner(
    stop_flag:Arc<AtomicBool>,directory:Arc<tempfile::TempDir>,limits:Arc<Mutex<(usize,u64)>>,
    children:Arc<Mutex<Vec<Capture>>>,report:Arc<Mutex<AsyncSaveStatus>>,ledger:Arc<ReplayLedger>,
)->io::Result<std::thread::JoinHandle<()>>{
    std::thread::Builder::new().name("aurora-rec-ring-prune".into()).spawn(move||{
        let root=directory.path();
        while !stop_flag.load(Ordering::Acquire){
            std::thread::sleep(Duration::from_millis(400));
            if stop_flag.load(Ordering::Acquire){break;}
            let (count_limit,budget)=*limits.lock().unwrap_or_else(|e|e.into_inner());
            let usage=(||->io::Result<usize>{
                // Include still-open data in capacity. Only encoder-asserted
                // closed fragments may ever be removed, and never while pinned.
                let mut used=0u64;
                for entry in fs::read_dir(root)?{
                    let p=entry?.path();
                    if !is_ring_segment_extension(&p){continue;}
                    let name=p.file_name().and_then(OsStr::to_str).ok_or_else(||io::Error::other("invalid segment name"))?;
                    if !name.starts_with(ledger.prefix.as_str()){return Err(io::Error::other("foreign replay segment"));}
                    let m=fs::symlink_metadata(&p)?;
                    if !m.is_file()||m.file_type().is_symlink(){return Err(io::Error::other("invalid segment"));}
                    used=used.saturating_add(m.len());
                }
                ledger.prune_closed_with(used, count_limit, budget,
                    || stop_flag.load(Ordering::Acquire), read_closed_segment_stamp, |path| fs::remove_file(path))
            })();
            let stopped={
                let mut group=children.lock().unwrap_or_else(|e|e.into_inner());
                group.is_empty()||group.iter_mut().any(|c|!c.running())
            };
            match usage {
                Err(err) => {
                    // An actual integrity/quota fault must still fence an
                    // already admitted reader even if Stop raced this check.
                    ledger.fail(recording_io_reason(err, "Replay stopped: storage quota or segment integrity error"));
                    finish_capture_set(&children);
                    if stopped { ledger.finish(); }
                    break;
                }
                Ok(_) if stopped => {
                    if !stop_flag.load(Ordering::Acquire) {
                        let source_stopped = ledger.state.lock().unwrap_or_else(|e| e.into_inner()).source_stopped;
                        if !source_stopped { ledger.fail(capture_exited_reason()); }
                    }
                    finish_capture_set(&children);
                    ledger.finish();
                    break;
                }
                Ok(pruned) => {
                    let mut r=report.lock().unwrap_or_else(|e|e.into_inner());
                    r.ring_pruned=r.ring_pruned.saturating_add(pruned);
                }
            }
        }
    })
}

/// A capture, transcode or player worker must not survive the app that owns it.
pub(crate) fn media_command(bin: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(bin);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id() as libc::pid_t;
        // Only async-signal-safe syscalls run between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent { return Err(io::Error::from_raw_os_error(libc::ESRCH)); }
                Ok(())
            });
        }
    }
    cmd
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn spawn_linux_ring_recorder(recorder:&RecorderBackend,video:RecordingVideo,ledger:Arc<ReplayLedger>,grant:CaptureGrant)
->Result<Vec<Capture>,&'static str>{
    if !grant.valid(){return Err("Current recording authorization expired");}
    let RecorderBackend::NativeGameCaptureFfmpeg{ffmpeg,encoder}=recorder else{return Err("Approved game recording backend is unavailable");};
    let pattern=ledger.root.join(format!("{}%06d.ts",ledger.prefix));
    screencopy::Capture::start(ffmpeg,*encoder,video,screencopy::Target::Ring(pattern,ledger.clone()),grant)
        .map(|h|vec![Capture::Native(h)])
        .map_err(|_|ledger.failure_reason().unwrap_or_else(unavailable_reason))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn spawn_linux_recorder(
    recorder:&RecorderBackend,output:&Path,video:RecordingVideo,grant:CaptureGrant,
)->Result<Capture,&'static str>{
    let RecorderBackend::NativeGameCaptureFfmpeg{ffmpeg,encoder}=recorder
        else{return Err("Approved managed game recording backend is unavailable");};
    if !grant.valid(){return Err("Current recording authorization expired");}
    // Do not block the main observer that renews the exact launch lease.
    // The pending worker rechecks the current encoder and verifier with the
    // target-geometry encode/decode proof before reporting a ready capture.
    screencopy::Capture::start_pending(ffmpeg,*encoder,video,
        screencopy::Target::Manual(output.to_owned()),grant)
        .map(Capture::Native).map_err(|_|unavailable_reason())
}

// Non-ARM Linux still supports local trim, but has no managed game source.
#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn spawn_linux_ring_recorder(
    _recorder: &RecorderBackend,
    _video: RecordingVideo,
    _ledger: Arc<ReplayLedger>,
    _grant: CaptureGrant,
) -> Result<Vec<Capture>, &'static str> {
    Err(unavailable_reason())
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn spawn_linux_recorder(
    _recorder: &RecorderBackend,
    _output: &Path,
    _video: RecordingVideo,
    _grant: CaptureGrant,
) -> Result<Capture, &'static str> {
    Err(unavailable_reason())
}

#[cfg(any(test, target_os = "linux"))]
fn wait_through_interrupt<T>(mut wait: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match wait() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

/// Child::drop alone does not reap a process. Even a failed kill (e.g. the
/// child just exited) must lead to wait, including across interrupted syscalls.
#[cfg(target_os = "linux")]
fn terminate_and_reap(child: &mut std::process::Child) {
    drop(child.stdin.take());
    let _ = child.kill();
    let _ = wait_through_interrupt(|| child.wait());
}

#[cfg(target_os = "linux")]
fn stop_child_gracefully(child: &mut std::process::Child) -> bool {
    match wait_through_interrupt(|| child.try_wait()) {
        Ok(Some(status)) => return status.success(),
        Ok(None) => {}
        // We cannot establish ownership of a live process from a failed wait.
        Err(_) => return false,
    }
    let pid = child.id() as libc::pid_t;
    if pid > 0 {
        // Send SIGINT so wf-recorder / gst-launch-1.0 -e finalizes the MP4 moov atom.
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        match wait_through_interrupt(|| child.try_wait()) {
            Ok(Some(status)) => return status.success() || status.code() == Some(130) || {
                use std::os::unix::process::ExitStatusExt;
                status.signal() == Some(libc::SIGINT)
            },
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return false,
        }
    }
    terminate_and_reap(child);
    // Forced termination reaps the process, but does not prove the encoder finalized its stream.
    false
}

#[cfg(test)]
mod tests {

    #[test]
    fn w52_scoped_clip_export_never_defaults_or_accepts_missing_audio() {
        assert_eq!(super::scoped_clip_audio_map(true), ["-map", "0:a:0"]);
        assert_eq!(super::scoped_clip_audio_map(false), ["-an"]);
    }

    #[test]
    fn w52_surface_rotation_delayed_claim_cannot_acquire_a_replacement() {
        use super::*;
        use std::cell::Cell;
        let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "SYNTHETIC".into() };
        let old = CaptureGrant::new(scope.clone(), Instant::now());
        let window = Cell::new((7_u64, 2, 2));
        let claims = Cell::new(0);
        let open = |s: &RecordingScope| {
            assert_eq!(s, &scope);
            claims.set(claims.get() + 1);
            Ok(window.get())
        };
        assert!(old.valid()); // worker already passed its outer startup check
        old.revoke(); // mandatory None observation before a new worker
        window.set((8, 2, 2)); // identical app, output and dimensions
        assert_eq!(old.claim_game_source(open).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(claims.get(), 0); // never requested even the replacement's first fd
        let fresh = CaptureGrant::new(scope.clone(), Instant::now());
        assert_eq!(fresh.claim_game_source(open).unwrap(), (8, 2, 2));
        assert_eq!(claims.get(), 1);
    }

    #[test]
    fn w52_surface_rotation_retires_before_drop_and_only_recycles_under_consent() {
        use super::*;
        use std::cell::Cell;
        struct Buffer<'a> {
            live: &'a Cell<bool>,
            releases: &'a Cell<usize>,
            gate: &'a CaptureGrant,
        }
        impl Drop for Buffer<'_> {
            fn drop(&mut self) {
                if self.live.get() {
                    // Mirrors the descriptor's drop-triggered request for a new frame.
                    assert!(matches!(self.gate.seen.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
                    self.releases.set(self.releases.get() + 1);
                }
            }
        }
        let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "SYNTHETIC".into() };
        // Active source, ordinary Stop with same source, same-size replacement
        // with or without a racing Stop, and failure before explicit recycle.
        for (same, authorized, recycle, expected_close, expected_release) in [
            (true, true, true, None, 1), (true, false, true, Some("closed"), 0),
            (false, true, true, Some("lost"), 0), (false, false, true, Some("lost"), 0),
            (false, true, false, Some("lost"), 0),
        ] {
            let grant = CaptureGrant::new(scope.clone(), Instant::now());
            let live = Cell::new(true);
            let releases = Cell::new(0);
            let close = Cell::new(None);
            let held = HeldSurfaceFrame::new(Buffer { live: &live, releases: &releases, gate: &grant }, || {
                assert!(live.replace(false));
                close.set(Some(if same { "closed" } else { "lost" }));
            });
            if !authorized { grant.revoke(); }
            if recycle {
                held.recycle(&grant, || { assert!(authorized); same });
            } else {
                drop(held);
            }
            assert_eq!(close.get(), expected_close);
            assert_eq!(releases.get(), expected_release);
        }
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w34_storage_background_never_converts_busy_or_closed_scope_into_review() {
        use super::*;
        assert_eq!(storage_background_status(false,Some(true)),StorageBackgroundReviewState::NoAuthorizedContent);
        assert_eq!(storage_background_status(true,Some(true)),StorageBackgroundReviewState::Busy);
        assert_eq!(storage_background_status(true,Some(false)),StorageBackgroundReviewState::NoAuthorizedContent);
        assert_eq!(storage_background_status(true,None),StorageBackgroundReviewState::Unavailable);
    }

    fn synthetic_recording_tools(
        ffmpeg: Option<MediaToolProblem>,
        ffprobe: Option<MediaToolProblem>,
    ) -> RecordingTools {
        RecordingTools::inspect(
            |name| {
                let issue = match name {
                    "ffmpeg" => ffmpeg,
                    "ffprobe" => ffprobe,
                    _ => panic!("unexpected tool"),
                };
                if issue == Some(MediaToolProblem::Missing) {
                    Err(MediaToolProblem::Missing)
                } else {
                    Ok(PathBuf::from(name))
                }
            },
            |path| match path.to_str() {
                Some("ffmpeg") => ffmpeg.map_or(Ok(()), Err),
                Some("ffprobe") => ffprobe.map_or(Ok(()), Err),
                _ => panic!("unexpected tool"),
            },
        )
    }

    #[test]
    fn ui_w22_recording_readiness_needs_both_tools_in_all_combinations() {
        for has_ffmpeg in [false, true] {
            for has_ffprobe in [false, true] {
                let tools = synthetic_recording_tools(
                    (!has_ffmpeg).then_some(MediaToolProblem::Missing),
                    (!has_ffprobe).then_some(MediaToolProblem::Missing),
                );
                let path = has_ffmpeg.then(|| PathBuf::from("ffmpeg"));
                let mut calls = 0;
                let found = build_native_discovery(tools, path.clone(), Some(|_: &Path| {
                    calls += 1;
                    Some(VideoEncoder::X264)
                }));
                let expected = has_ffmpeg && has_ffprobe;
                assert_eq!(found.tools.paths().is_ok(), expected);
                assert_eq!(found.caps.recorder.is_some(), expected);
                assert_eq!(calls, if expected { 1 } else { 0 });
                // Playback availability is independent of the pair.
                assert_eq!(found.caps.ffmpeg, path);
            }
        }
    }

    #[test]
    fn ui_w22_recording_probe_reports_permission_timeout_and_abnormal_exit() {
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert_eq!(MediaToolProblem::from_io(&denied), MediaToolProblem::PermissionDenied);
        for issue in [MediaToolProblem::PermissionDenied, MediaToolProblem::TimedOut, MediaToolProblem::Failed] {
            let tools = synthetic_recording_tools(None, Some(issue));
            let found = build_native_discovery(tools, Some(PathBuf::from("ffmpeg")),
                Some(|_: &Path| panic!("validator failure must not probe an encoder")));
            assert_eq!(found.tools.paths(), Err(issue.reason(true)));
            assert_eq!(found.caps.unavailable_reason_text(), issue.reason(true));
        }
    }

    #[test]
    fn ui_w22_recording_probe_cache_retries_and_recovers_without_stale_readiness() {
        let mut cell = ProbeCell::default();
        let now = Instant::now();
        assert!(cell.begin(now));
        assert!(cell.fresh(now).is_none());
        assert!(!cell.begin(now));
        cell.finish(now, Err("synthetic worker unavailable"));
        assert_eq!(cell.fresh(now).unwrap().as_ref().unwrap_err(), &"synthetic worker unavailable");
        assert!(!cell.begin(now + Duration::from_secs(4)));
        let recovered_at = now + Duration::from_secs(5);
        assert!(cell.begin(recovered_at));
        assert!(cell.fresh(recovered_at).is_none());
        let good = build_native_discovery(synthetic_recording_tools(None, None),
            Some(PathBuf::from("ffmpeg")), Some(|_: &Path| Some(VideoEncoder::X264)));
        cell.finish(recovered_at, Ok(good));
        assert!(cell.fresh(recovered_at).unwrap().as_ref().unwrap().tools.paths().is_ok());
        let refresh_at = recovered_at + Duration::from_secs(23);
        assert!(cell.begin(refresh_at));
        assert!(cell.fresh(refresh_at).is_some());
        assert!(cell.fresh(recovered_at + Duration::from_secs(30)).is_none());
        assert_eq!(cell.last_ffmpeg.as_deref(), Some(Path::new("ffmpeg")));
    }

    #[test]
    fn ui_w22_clip_trim_preflight_does_not_need_sway_or_hardware_encoder() {
        let tools = synthetic_recording_tools(None, None);
        let found = build_native_discovery(tools, Some(PathBuf::from("ffmpeg")), None::<fn(&Path) -> Option<VideoEncoder>>);
        assert!(found.caps.recorder.is_none());
        assert_eq!(found.tools.paths().unwrap(), (Path::new("ffmpeg"), Path::new("ffprobe")));
        let found = build_native_discovery(synthetic_recording_tools(None, None),
            Some(PathBuf::from("ffmpeg")), Some(|_: &Path| None));
        assert!(found.caps.recorder.is_none());
        assert!(found.tools.paths().is_ok());
    }

    #[test]
    fn m4_w22_absent_native_source_keeps_verified_clip_tools() {
        #[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
        let select_encoder = native_capture_encoder_probe();
        #[cfg(not(all(target_os = "linux", not(target_arch = "aarch64"))))]
        let select_encoder = None::<fn(&Path) -> Option<VideoEncoder>>;

        let found = build_native_discovery(
            synthetic_recording_tools(None, None),
            Some(PathBuf::from("ffmpeg")),
            select_encoder,
        );
        assert_eq!(found.caps.recorder, None);
        assert_eq!(found.caps.unavailable_reason, BackendUnavailableReason::GameCaptureOnly);
        assert_eq!(found.caps.ffmpeg.as_deref(), Some(Path::new("ffmpeg")));
        assert_eq!(found.tools.paths(), Ok((Path::new("ffmpeg"), Path::new("ffprobe"))));
    }

    #[test]
    fn ui_w22_rejected_trim_target_leaves_no_published_file() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.mp4");
        let target = dir.path().join("result.mp4");
        fs::write(&source, b"synthetic source").unwrap();
        let result = export_trim_with_publication(dir.path(), &source,
            TrimSourceStamp::read(&source).unwrap(), &target, |mut stage| {
                stage.write_all(b"rejected staged data").unwrap();
                Err("synthetic target verification failed")
            }, |_| panic!("rejected target must never publish"));
        assert_eq!(result, Err("synthetic target verification failed"));
        assert!(!target.exists());
        assert_eq!(fs::read(&source).unwrap(), b"synthetic source");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn settings_inspection_does_not_consume_the_save_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = RecordingManager::new_for_test(dir.path().join("cfg.json"), dir.path().to_path_buf(),
            BackendCaps::default());
        { let mut s = mgr.async_save.lock().unwrap(); s.last_error = Some("export failed");
          s.pending_delivery.push_back(RecordingSaveReceipt { job_id: 1, requested_app_id: None, expected_path: None, result: Err("export failed"),scope:None,duration_ms:None,recovery_path:None }); }
        let shown = mgr.display_status();
        assert!(shown.contains(i18n::t!("Recording save not confirmed")));
        assert!(!shown.contains("export failed")); // raw diagnostic stays with the receipt
        assert_eq!(mgr.take_completed_save(), Some(Err("export failed")));
    }

    use super::*;

    #[test]
    fn disabled_capture_never_starts_a_process_and_ring_names_cannot_add_directives() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = RecordingManager::new_for_test(dir.path().join("cfg.json"), dir.path().join("recordings"),
            BackendCaps { recorder: Some(RecorderBackend::WfRecorder("not-a-real-tool".into())),
                ffmpeg: None, unavailable_reason: BackendUnavailableReason::Generic });
        assert_eq!(mgr.start_manual(Some(3), 1), Err(i18n::t!("Enable recording in Settings first")));
        assert!(!mgr.is_recording());
        assert!(!dir.path().join("recordings").exists());
        assert!(is_ring_segment_extension(Path::new("ring_123_000017.ts")));
        for bad in ["clip.ts", "ring_123_.ts", "ring_1_2_3.ts", "ring_1_2.mkv", "ring_1_2'file.ts"] {
            assert!(!is_ring_segment_extension(Path::new(bad)));
        }
    }

    #[test]
    fn w52_recording_height_caps_keep_legacy_native_and_never_enlarge() {
        let mut cfg: RecordingConfig = serde_json::from_str(
            r#"{"mode":"Manual","quality":"High","buffer_minutes":15,"max_storage_gb":12}"#
        ).unwrap();
        let started = cfg.video();
        assert_eq!(started.resize(3840, 2160), None);
        assert_eq!(RECORDING_MAX_HEIGHTS, [0, 1440, 1200, 1080, 800, 720, 480]);
        for cap in RECORDING_MAX_HEIGHTS {
            cfg.max_height = cap;
            let saved: RecordingConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
            assert_eq!(saved.clamped(), cfg);
            let video = cfg.video();
            assert_eq!(video.resize(640, 480), None);
            if cap == 0 { continue; }
            let h = u32::from(cap);
            assert_eq!(video.resize(1920, h), None);
            for (w0, h0) in [(3840, 2160), (3440, 1600), (1080, 1920), (2559, 1599)] {
                let (w, out_h) = video.resize(w0, h0).unwrap();
                assert_eq!(out_h, h);
                assert!(w > 0 && w <= w0 && w % 2 == 0);
                assert!((w * h0).abs_diff(w0 * h) <= h0);
            }
        }
        assert_eq!(started.resize(3840, 2160), None);
        assert_ne!(started, cfg.video());
        cfg.max_height = 999;
        let safe = cfg.clamped();
        assert_eq!(safe.video(), started);
        assert_eq!(safe.mode, RecordingMode::Manual);
        assert_eq!((safe.buffer_minutes, safe.max_storage_gb), (15, 12));
    }

    #[test]
    fn w52_recording_writeback_preserves_only_proven_os_space_causes() {
        use io::ErrorKind;
        for (kind, expected) in [
            (ErrorKind::StorageFull, RECORDING_VOLUME_FULL),
            (ErrorKind::QuotaExceeded, RECORDING_FILESYSTEM_QUOTA),
            (ErrorKind::ReadOnlyFilesystem, RECORDING_VOLUME_READ_ONLY),
            (ErrorKind::NotFound, RECORDING_VOLUME_MISSING),
            (ErrorKind::PermissionDenied, RECORDING_VOLUME_PERMISSION_DENIED),
            (ErrorKind::Other, "Replay writeback failed"),
        ] {
            assert_eq!(recording_io_reason(io::Error::from(kind), "Replay writeback failed"), expected);
        }
        #[cfg(target_os = "linux")]
        for (errno, expected) in [
            (libc::ENOSPC, RECORDING_VOLUME_FULL),
            (libc::EDQUOT, RECORDING_FILESYSTEM_QUOTA),
            (libc::EROFS, RECORDING_VOLUME_READ_ONLY),
            (libc::ENOENT, RECORDING_VOLUME_MISSING),
            (libc::ENODEV, RECORDING_VOLUME_MISSING),
            (libc::ENXIO, RECORDING_VOLUME_MISSING),
            (libc::ESTALE, RECORDING_VOLUME_MISSING),
            (libc::EACCES, RECORDING_VOLUME_PERMISSION_DENIED),
            (libc::EIO, RECORDING_VOLUME_IO_ERROR),
            (libc::EINVAL, "Replay writeback failed"),
        ] {
            assert_eq!(recording_io_reason(io::Error::from_raw_os_error(errno), "Replay writeback failed"), expected);
        }
        assert_eq!(check_publication_budget(10, 1, 10, 10, 10), Err("Recording storage limit reached"));
    }

    #[test]
    fn w52_recording_hardware_preference_defaults_and_freezes_capture_candidates() {
        let old: RecordingConfig = serde_json::from_str(
            r#"{"mode":"Manual","quality":"High","buffer_minutes":30,"max_storage_gb":8}"#,
        ).unwrap();
        assert!(old.allow_hardware_encoding);
        let current = old.video();
        let next = RecordingConfig { allow_hardware_encoding: false, ..old.clone() };
        let reopened: RecordingConfig = serde_json::from_str(&serde_json::to_string(&next).unwrap()).unwrap();
        assert_eq!(reopened, next);
        assert!(!reopened.clamped().video().allow_hardware_encoding);
        assert!(current.allow_hardware_encoding);
        let listing = " V..... h264_v4l2m2m\n V..... libx264\n V..... libopenh264";
        assert_eq!(VideoEncoder::capture_candidates(listing, true).collect::<Vec<_>>(),
            [VideoEncoder::V4l2, VideoEncoder::X264, VideoEncoder::OpenH264]);
        assert_eq!(VideoEncoder::capture_candidates(listing, false).collect::<Vec<_>>(),
            [VideoEncoder::X264, VideoEncoder::OpenH264]);
        assert!(VideoEncoder::capture_candidates(" V..... h264_v4l2m2m", false).next().is_none());
    }

    #[test]
    fn w52_recording_hardware_save_failure_keeps_current_preferences() {
        let initial = RecordingConfig { mode: RecordingMode::Manual, ..Default::default() };
        let mut manager = RecordingManager::in_memory_for_test(initial.clone(), BackendCaps::default());
        assert!(manager.update_hardware_encoding(false).is_err()); // no storage in this fixture
        assert_eq!(manager.config(), &initial);
        assert!(!manager.is_recording());
        assert!(manager.running_scope().is_none());
    }

    #[test]
    fn config_clamps_buffer_minutes_and_storage_quota() {
        let too_low = RecordingConfig {
            mode: RecordingMode::Background,
            buffer_minutes: 0,
            quality: RecordingQuality::Low,
            max_height: 0,
            max_storage_gb: 0,
            ..Default::default()
        }
        .clamped();
        assert_eq!(too_low.buffer_minutes, MIN_BUFFER_MINUTES);
        assert_eq!(too_low.max_storage_gb, MIN_STORAGE_GB);

        let too_high = RecordingConfig {
            mode: RecordingMode::Manual,
            buffer_minutes: 999,
            quality: RecordingQuality::High,
            max_height: 0,
            max_storage_gb: 500,
            ..Default::default()
        }
        .clamped();
        assert_eq!(too_high.buffer_minutes, MAX_BUFFER_MINUTES);
        assert_eq!(too_high.max_storage_gb, MAX_STORAGE_GB);

        let in_range = RecordingConfig {
            mode: RecordingMode::Background,
            buffer_minutes: 45,
            quality: RecordingQuality::Medium,
            max_height: 0,
            max_storage_gb: 16,
            ..Default::default()
        }
        .clamped();
        assert_eq!(in_range.buffer_minutes, 45);
        assert_eq!(in_range.max_storage_gb, 16);
        assert_eq!(in_range.max_storage_bytes(), 16 * BYTES_PER_GIB);
    }

    #[test]
    fn w07_recording_fifo_and_typed_receipts_preserve_two_independent_outcomes() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = RecordingManager::new_for_test(dir.path().join("cfg.json"),dir.path().join("recordings"),BackendCaps::default());
        let shared = mgr.async_save.clone();
        let a = unique_clip_path(dir.path(),"aurora_replay",42,1);
        let b = unique_clip_path(dir.path(),"aurora_replay",42,1);
        assert_ne!(a,b);
        assert!(!a.exists() && !b.exists());
        shared.lock().unwrap().in_flight = 2;
        record_async_save_receipt(&shared, 9, Some(99), Some(b.clone()), Err("failed B"));
        record_async_save_receipt(&shared, 8, Some(42), Some(a.clone()), Ok(Some(a.clone())));
        assert_eq!(mgr.take_completed_save_receipt(),Some(RecordingSaveReceipt{
            job_id:9,requested_app_id:Some(99),expected_path:Some(b),result:Err("failed B"),scope:None,duration_ms:None,recovery_path:None}));
        assert_eq!(mgr.take_completed_save(),Some(Ok(a)));
        assert_eq!(mgr.take_completed_save(),None);
        assert_eq!(shared.lock().unwrap().in_flight,0);
    }

    #[test]
    fn w07_recording_mode_save_failure_and_cold_background_do_not_start_capture() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("cfg.json");
        let mut prefs=RecordingConfig::default();
        prefs.mode=RecordingMode::Background;
        save_config_to(&path,&prefs).unwrap();
        let mut mgr=RecordingManager::new_for_test(path.clone(),dir.path().join("recordings"),BackendCaps::default());
        assert_eq!(mgr.config().mode,RecordingMode::Background);
        assert!(!mgr.background_capture_requested());
        assert!(!mgr.is_recording());
        assert!(mgr.start_background_capture().is_err());
        let blocker=dir.path().join("blocker");
        fs::write(&blocker,b"unchanged").unwrap();
        mgr.config_path=Some(blocker.join("cfg.json"));
        let mut next=prefs.clone();next.mode=RecordingMode::Off;
        assert!(mgr.update_config(next.clone()).is_err());
        assert_eq!(mgr.config(),&prefs);
        assert_eq!(load_config_from(&path),prefs);
        assert!(!dir.path().join("recordings").exists());

        // Injected write failure while an active manual session is running:
        // must report Persist error and preserve both preference and live grant.
        let scope = RecordingScope { account: 7, app_id: 42, session: 9, output: "synthetic".into() };
        let manual_prefs = RecordingConfig { mode: RecordingMode::Manual, ..prefs.clone() };
        save_config_to(&path, &manual_prefs).unwrap();
        mgr.config = manual_prefs.clone();
        let now = Instant::now();
        let live_grant = CaptureGrant::new(scope.clone(), now);
        mgr.observed = Some((scope.clone(), now));
        mgr.capture_scope = Some(scope.clone());
        mgr.consent = Some(live_grant.clone());
        mgr.state = RecordingState::Recording { started_unix_secs: 100, app_id: Some(scope.app_id) };
        mgr.active_output = Some(dir.path().join("recordings").join("synthetic_clip.mp4"));
        assert!(matches!(
            mgr.update_config_detailed(next.clone()),
            Err(RecordingConfigUpdateError::Persist(_))
        ));
        assert_eq!(mgr.config(), &manual_prefs);
        assert_eq!(load_config_from(&path), manual_prefs);
        assert!(live_grant.valid());
        assert_eq!(mgr.capture_scope.as_ref(), Some(&scope));
        assert!(matches!(mgr.state, RecordingState::Recording { .. }));

        // Committed Off + injected close-worker spawn failure:
        // preference MUST stay Off (disk + memory), live grant MUST be revoked,
        // capture MUST NOT roll back or auto-start, and the known receipt stays intact.
        mgr.config_path = Some(path.clone());
        mgr.fail_save_worker_spawn = true;
        let commit = mgr.update_config_detailed(next.clone()).unwrap();
        assert_eq!(commit.mode, RecordingMode::Off);
        let failed_job = match commit.teardown {
            RecordingTeardownOutcome::Failed {
                scope: teardown_scope,
                job_id: Some(job_id),
                reason,
                recovery_path,
            } => {
                assert_eq!(teardown_scope.as_ref(), Some(&scope));
                assert_eq!(reason, "Failed to spawn recording save worker");
                assert!(recovery_path.is_none());
                job_id
            }
            other => panic!("expected committed Off with Failed teardown, got {other:?}"),
        };
        assert_eq!(mgr.config().mode, RecordingMode::Off);
        assert_eq!(load_config_from(&path).mode, RecordingMode::Off);
        assert!(!live_grant.valid());
        assert!(mgr.capture_scope.is_none() && mgr.consent.is_none());
        assert!(!mgr.background_capture_requested() && !mgr.is_recording());
        let known = mgr.save_receipt(&scope, failed_job).expect("known teardown receipt");
        assert_eq!(known.job_id, failed_job);
        assert_eq!(known.scope.as_ref(), Some(&scope));
        assert_eq!(known.result, Err("Failed to spawn recording save worker"));
        assert_eq!(known.duration_ms, None);
        let drained = mgr.take_completed_save_receipt().expect("queued teardown receipt");
        assert_eq!(drained, known);

        // Committed Off + active close worker launched:
        // reports truthful Stopping without claiming early worker exit or rolling back.
        save_config_to(&path, &manual_prefs).unwrap();
        mgr.config = manual_prefs;
        let second_grant = CaptureGrant::new(scope.clone(), Instant::now());
        mgr.observed = Some((scope.clone(), Instant::now()));
        mgr.capture_scope = Some(scope.clone());
        mgr.consent = Some(second_grant.clone());
        mgr.state = RecordingState::Recording { started_unix_secs: 200, app_id: Some(scope.app_id) };
        mgr.active_output = Some(dir.path().join("recordings").join("synthetic_clip_2.mp4"));
        let stopping = mgr.update_config_detailed(next).unwrap();
        assert_eq!(stopping.mode, RecordingMode::Off);
        let stopping_job = match stopping.teardown {
            RecordingTeardownOutcome::Stopping { scope: teardown_scope, job_id: Some(job_id) } => {
                assert_eq!(teardown_scope.as_ref(), Some(&scope));
                job_id
            }
            other => panic!("expected committed Off with Stopping teardown, got {other:?}"),
        };
        assert_eq!(mgr.config().mode, RecordingMode::Off);
        assert_eq!(load_config_from(&path).mode, RecordingMode::Off);
        assert!(!second_grant.valid());
        assert!(mgr.capture_scope.is_none() && mgr.consent.is_none());
        assert!(!mgr.background_capture_requested());
        mgr.wait_for_save_for_test(Duration::from_secs(5));
        let settled = mgr.take_completed_save_receipt().expect("launched close receipt");
        assert_eq!(settled.job_id, stopping_job);
        assert!(settled.result.is_err());
    }

    #[test]
    fn w53_cancelled_unexited_job_does_not_block_independent_ready_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("cfg.json"),
            dir.path().join("recordings"),
            BackendCaps::default(),
        );
        let owner = RecordingScope { account: 7, app_id: 42, session: 9, output: "synthetic".into() };
        let other = RecordingScope { session: 10, ..owner.clone() };
        mgr.observe_running_scope(Some(owner.clone()));

        let cancelled_permit = PublicationPermit::new().for_managed_save();
        let ready_permit = PublicationPermit::new().for_managed_save();
        let (release, wait) = std::sync::mpsc::channel();
        let cancelled_worker = Arc::clone(cancelled_permit.4.as_ref().unwrap());
        cancelled_worker.attach_worker(std::thread::spawn(move || { let _ = wait.recv(); }));
        cancelled_worker.advances_to(SaveJobPhase::WritingClip);
        {
            let mut status = mgr.async_save.lock().unwrap();
            status.in_flight = 2;
            status.scoped_pending.insert(501, owner.clone());
            status.save_permits.insert(501, cancelled_permit.clone());
            status.scoped_pending.insert(502, other.clone());
            status.save_permits.insert(502, ready_permit.clone());
        }

        assert!(mgr.try_cancel_qam_save_job(&owner, 501));
        record_scoped_save_receipt(
            &mgr.async_save, 501, Some(owner.app_id), None, Some(owner.clone()),
            Err("Recording publication authorization revoked"), None, None,
        );
        assert!(ready_permit.publish(|| Ok(())).is_ok());
        let expected_ready = dir.path().join("recordings").join("ready_502.mp4");
        record_scoped_save_receipt(
            &mgr.async_save, 502, Some(other.app_id), Some(expected_ready.clone()), Some(other.clone()),
            Ok(Some(expected_ready.clone())), Some(5300), None,
        );

        // Job 501 is at pending_delivery.front() and still gated on its unexited worker,
        // but independent job 502 must be delivered immediately and once.
        let delivered = mgr.take_completed_save_receipt().expect("ready job must not be blocked");
        assert_eq!(delivered.job_id, 502);
        assert_eq!(delivered.result, Ok(expected_ready));
        assert_eq!(delivered.duration_ms, Some(5300));
        assert!(mgr.take_completed_save_receipt().is_none());
        assert!(mgr.save_receipt(&owner, 501).is_none());
        assert!(mgr.is_saving());

        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cancelled_worker.worker_exited() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let cancelled = mgr.take_completed_save_receipt().expect("cancelled job ready after exit");
        assert_eq!(cancelled.job_id, 501);
        assert_eq!(cancelled.result, Err(SAVE_JOB_CANCELLED));
        assert!(mgr.take_completed_save_receipt().is_none());
        assert!(!mgr.is_saving());
    }

    #[test]
    fn usage_probe_drops_stale_full_snapshot_before_a_hung_refresh_returns() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let full = RecordingUsage { saved_count: 1, saved_bytes: 100, ring_bytes: 0 };
        let smaller = RecordingUsage { saved_bytes: 37, ..full };
        let mut probe = UsageProbe::default();
        let cold = probe.begin(at(0)).unwrap();
        probe.finish(cold, at(250), Ok(full));
        assert_eq!(probe.snapshot(at(3249)), Some(Ok(full)));
        assert_eq!(probe.begin(at(3249)), None);
        let hung = probe.begin(at(3250)).unwrap();
        assert_eq!(probe.snapshot(at(5999)), Some(Ok(full)));
        assert_eq!(probe.snapshot(at(6000)), None);
        assert_eq!(probe.begin(at(8250)), None);
        assert_eq!(probe.snapshot(at(8250)), Some(Err(USAGE_PROBE_UNAVAILABLE)));
        let retry = probe.begin(at(11250)).unwrap();
        assert_ne!(hung, retry);
        assert_eq!(probe.snapshot(at(11250)), None);
        probe.finish(retry, at(11400), Ok(smaller));
        probe.finish(hung, at(11500), Ok(full));
        assert_eq!(probe.snapshot(at(11500)), Some(Ok(smaller)));
        assert_eq!(probe.begin(at(14399)), None);
    }

    #[test]
    fn usage_probe_bounds_physically_stuck_workers_and_reuses_only_returned_slots() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut probe = UsageProbe::default();
        let first = probe.begin(at(0)).unwrap();
        assert_eq!(probe.begin(at(5000)), None);
        let second = probe.begin(at(8000)).unwrap();
        assert_ne!(first, second);
        assert_eq!(probe.begin(at(13000)), None);
        for ms in (16000..48000).step_by(1000) {
            assert_eq!(probe.begin(at(ms)), None);
            assert_eq!(probe.snapshot(at(ms)), Some(Err(USAGE_PROBE_UNAVAILABLE)));
        }
        probe.finish(first, at(48000), Ok(RecordingUsage::default()));
        assert_eq!(probe.snapshot(at(48000)), Some(Err(USAGE_PROBE_UNAVAILABLE)));
        let replacement = probe.begin(at(48000)).unwrap();
        assert_eq!(replacement, first);
        probe.finish(second, at(48100), Err(USAGE_PROBE_UNAVAILABLE));
        assert_eq!(probe.snapshot(at(48100)), None);
        probe.finish(replacement, at(48200), Ok(RecordingUsage::default()));
        assert_eq!(probe.snapshot(at(48200)), Some(Ok(RecordingUsage::default())));
    }

    #[test]
    fn usage_probe_rejects_deadline_completion_and_recovers_from_io_spawn_or_unwind_failure() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut probe = UsageProbe::default();
        let slot = probe.begin(at(0)).unwrap();
        probe.finish(slot, at(5000), Ok(RecordingUsage::default()));
        assert_eq!(probe.snapshot(at(5000)), Some(Err(USAGE_PROBE_UNAVAILABLE)));
        assert_eq!(probe.begin(at(7999)), None);
        let spawn = probe.begin(at(8000)).unwrap();
        assert_eq!(spawn, slot); // the completed, expired worker released its slot
        probe.finish(spawn, at(8000), Err(USAGE_PROBE_UNAVAILABLE));
        let io = measure_usage_probe(|| Err(io::Error::from(io::ErrorKind::PermissionDenied)));
        let unwind = measure_usage_probe(|| panic!("synthetic usage scan unwind"));
        assert_eq!(io, unwind);
        for (now, error) in [(11000, io), (14000, unwind)] {
            let attempt = probe.begin(at(now)).unwrap();
            probe.finish(attempt, at(now), error);
            assert_eq!(probe.snapshot(at(now)), Some(Err(USAGE_PROBE_UNAVAILABLE)));
        }
        let retry = probe.begin(at(17000)).unwrap();
        probe.finish(retry, at(17001), Ok(RecordingUsage::default()));
        assert_eq!(probe.snapshot(at(17001)), Some(Ok(RecordingUsage::default())));
    }

    #[test]
    fn w31_saved_publication_exact_quota_bounds_and_lowered_or_revoked_admission() {
        assert!(check_publication_budget(99,2,100,100,u64::MAX).is_err()); // one byte remains
        assert!(check_publication_budget(99,1,100,100,u64::MAX).is_ok());
        assert!(check_publication_budget(0,0,100,100,u64::MAX).is_err());
        assert!(check_publication_budget(u64::MAX,1,u64::MAX,u64::MAX,u64::MAX).is_err());
        assert!(check_publication_budget(0,5,100,100,4).is_err()); // captured original clip cap
        let current=Arc::new(AtomicU64::new(100));
        let quota=PublicationQuota::new(PathBuf::from("memory-only"),current.clone(),100,90);
        assert!(quota.check(90,8).is_ok());
        current.store(95,Ordering::Release); // changed while export was underway
        assert!(quota.check(90,8).is_err());
        current.store(200,Ordering::Release); // no loosen of original grant
        assert!(quota.check(90,11).is_err());
        assert!(quota.check(90,10).is_ok());
        let permit=PublicationPermit::new();
        let result=permit.publish(||{
            permit.revoke(); // already claimed but no physical link yet
            assert!(!permit.not_expired());
            Err::<(),_>("Recording publication authorization revoked")
        });
        assert!(result.is_err());
        assert!(!permit.valid());
    }

    #[test]
    fn w31_two_same_root_jobs_cannot_each_spend_the_same_remaining_bytes() {
        let root=RecordingPublicationRoot{canonical:PathBuf::from("memory-only-root"),
            #[cfg(unix)] device_inode:(901,902)};
        #[cfg(unix)]
        {
            let alias=RecordingPublicationRoot{canonical:PathBuf::from("memory-only-alias"),device_inode:(901,902)};
            assert!(Arc::ptr_eq(&publication_root_lock(root.lock_key()).unwrap(),
                &publication_root_lock(alias.lock_key()).unwrap()));
        }
        let gate=publication_root_lock(root.lock_key()).unwrap();
        let same=publication_root_lock(root.lock_key()).unwrap();
        assert!(Arc::ptr_eq(&gate,&same));
        let published=AtomicU64::new(90); // includes the trim original; no private stage
        let budget=Arc::new(AtomicU64::new(100));
        let barrier=std::sync::Barrier::new(2);
        let successes=AtomicU64::new(0);
        std::thread::scope(|threads| {
            for lock in [gate,same] {
                let budget=budget.clone();
                let (published,barrier,successes)=(&published,&barrier,&successes);
                threads.spawn(move||{
                    let admission=PublicationQuota::new(PathBuf::from("memory-only-root"),budget,100,100);
                    let permit=PublicationPermit::new();
                    barrier.wait();
                    let _serial=lock.lock().unwrap();
                    let used=published.load(Ordering::Acquire);
                    if admission.check(used,6).is_ok() {
                        permit.publish(||{published.store(used+6,Ordering::Release);
                            successes.fetch_add(1,Ordering::AcqRel);Ok(())}).unwrap();
                    }
                });
            }
        });
        assert_eq!(successes.load(Ordering::Acquire),1);
        assert_eq!(published.load(Ordering::Acquire),96);
        assert!(check_publication_budget(96,5,100,100,100).is_err());
        assert!(check_publication_budget(96,4,100,100,100).is_ok());
    }

    #[test]
    fn w31_private_stage_names_are_not_saved_budget_and_unindexed_final_name_is() {
        for name in [
            ".capture.mkv", ".trim-000.tmp", "clip.part.mkv", "clip.tmp.mp4",
            "clip.TMP.mp4", "clip.PaRt.mkv", "clip.pArT.MP4", "clip.TmP.WEBM",
            "ring_100_001.ts", "notes.txt",
        ] {
            assert!(local::media_manager::recording_in_scope(OsStr::new(name), None).is_none(), "{name}");
            assert!(!saved_recording_name(Path::new(name)), "{name}");
        }
        for name in [
            "aurora_clip_1.mp4", "aurora_clip_1.mkv", "aurora_replay_2.mp4",
            "aurora_clip_1-trim.mp4", "unindexed.MP4", "clip.PaRt.final.MkV",
            "clip.TMP.backup.WebM", "part.mp4", "tmp.mkv",
        ] {
            assert!(local::media_manager::recording_in_scope(OsStr::new(name), None).is_some(), "{name}");
            assert!(saved_recording_name(Path::new(name)), "{name}");
        }
        // In-memory simulation: the direct final link counts on its own
        // regardless of an unconfirmed index; the stage never adds twice.
        let used=70;
        let staged=30;
        assert!(check_publication_budget(used,staged,100,100,100).is_ok());
        assert!(check_publication_budget(used+staged,1,100,100,100).is_err());
    }

    #[test]
    fn w52_mixed_case_recording_stages_do_not_spend_saved_quota_or_get_removed() {
        // Synthetic files only, with no manifest, decoder, user data or cleanup.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let stages = [
            "clip.TMP.mp4", "clip.PaRt.mkv", "clip.part.MP4",
            "clip.TmP.WEBM", ".private.MKV",
        ];
        for name in stages {
            fs::write(root.join(name), [0x55; 120]).unwrap();
        }
        let finals = [
            ("aurora_clip_42_100.MP4", 30),
            ("unindexed.mkv", 40),
            ("clip.PaRt.final.WebM", 20),
        ];
        for (name, bytes) in finals {
            fs::write(root.join(name), vec![0x33; bytes]).unwrap();
        }
        // Both the display probe and replay/trim worker admission count all
        // three finished names, including unindexed imports. No stage counts.
        let expected = RecordingUsage { saved_count: 3, saved_bytes: 90, ring_bytes: 0 };
        assert_eq!(recording_usage(root).unwrap(), expected);
        let usage = saved_recording_usage(root).unwrap();
        assert_eq!(usage, expected);
        let quota = PublicationQuota::new(root.to_owned(), Arc::new(AtomicU64::new(100)), 100, 100);
        assert!(quota.check(usage.saved_bytes, 1).is_ok(), "early worker admission");
        assert!(quota.check(usage.saved_bytes, 10).is_ok(), "exact final allowance");
        assert!(quota.check(usage.saved_bytes, 11).is_err(), "one byte over");
        for name in stages {
            assert_eq!(fs::read(root.join(name)).unwrap(), vec![0x55; 120], "{name}");
        }
        for (name, bytes) in finals {
            assert_eq!(fs::read(root.join(name)).unwrap(), vec![0x33; bytes], "{name}");
        }
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w31_real_link_but_failed_index_retains_exact_original_job_path_not_success() {
        let owner=RecordingScope{account:9,app_id:11,session:13,output:"fixture".into()};
        let dir=tempfile::tempdir().unwrap();
        for name in ["fixture.mp4","fixture.mkv"] {
            let path=dir.path().join(name);
            fs::write(&path,b"synthetic identity fixture").unwrap();
            let stamp=TrimSourceStamp::read(&path).unwrap();
            let make=|| finish_linked_clip(&path,stamp,500,||Ok(()),||true,|_|Err(io::ErrorKind::Other.into()));
            let (result,duration,recovery)=checked_saved_result(make(),Some(&owner),77);
            assert_eq!(result,Err(UNCONFIRMED_INDEX));
            assert_eq!(duration,None);
            assert_eq!(recovery.as_deref(),Some(path.as_path()));
            let outcome=make();
            fs::write(&path,b"changed synthetic fixture").unwrap();
            assert_eq!(checked_saved_result(outcome,Some(&owner),77),
                (Err("Recording publication source or destination changed"),None,None));
        }
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w52_replay_link_writeback_failure_never_indexes_or_reports_saved() {
        let dir=tempfile::tempdir().unwrap();
        let target=dir.path().join("aurora_replay_11_10_0.mp4");
        let owner=RecordingScope{account:9,app_id:11,session:13,output:"synthetic".into()};
        fs::write(&target,b"synthetic directory sync fixture").unwrap();
        let decoded=TrimSourceStamp::read(&target).unwrap(); // fixture starts just after linking
        let failed=finish_linked_clip(&target,decoded,500,
            ||Err(io::ErrorKind::StorageFull.into()),||true,|_|panic!("index before durable name"));
        assert_eq!(checked_saved_result(failed,Some(&owner),77),
            (Err("Recording destination volume is full"),None,Some(target.clone())));
        assert!(read_published_asset(dir.path(),owner.account,77).is_none());
        let wrong=dir.path().join("other.mp4");
        fs::write(&wrong,b"synthetic directory sync fixture").unwrap();
        let mismatch=finish_linked_clip(&wrong,decoded,500,
            ||panic!("unrelated target"),||true,|_|panic!("must not index another file"));
        assert_eq!(checked_saved_result(mismatch,Some(&owner),77),
            (Err("Recording publication source or destination changed"),None,None));
        assert_eq!(fs::read(&target).unwrap().as_slice(),b"synthetic directory sync fixture");
        let phase=std::cell::Cell::new(0);
        let indexed=finish_linked_clip(&target,decoded,500,
            ||{phase.set(1);Ok(())},
            ||{assert_eq!(phase.get(),1);phase.set(2);true},
            |stamp|{assert_eq!(phase.get(),2);assert_eq!(stamp,decoded);Ok(())});
        assert!(indexed.index_result.is_ok()); // callback order only, not a media success receipt
    }

    #[test]
    fn w53_m35o_usage_requires_current_data_root_and_recovers_without_changing_budget() {
        let sandbox = tempfile::tempdir().unwrap();
        let mount = sandbox.path().join("synthetic-volume");
        let data = mount.join("data");
        let root = recordings_below_data_root(&data);
        let detached = sandbox.path().join("detached");
        let sample = || measure_usage_probe(|| observe_recording_usage(&root, Some(&data), || Ok(())));
        let base = Instant::now();
        let mut probe = UsageProbe::default();
        let mut refresh = |seconds| {
            let now = base + Duration::from_secs(seconds);
            let slot = probe.begin(now).expect("fresh observation due");
            probe.finish(slot, now, sample());
            probe.snapshot(now).expect("current probe receipt")
        };

        fs::create_dir_all(&data).unwrap();
        let zero = RecordingUsage::default();
        assert_eq!(refresh(0).unwrap().settings(), Ok(zero)); // aurora/recordings never created
        assert!(!root.exists());
        fs::create_dir_all(&root).unwrap();
        assert_eq!(refresh(4).unwrap().settings(), Ok(zero)); // actually empty shelf
        fs::write(root.join("a.mp4"), b"1234").unwrap();
        let first = RecordingUsage { saved_count: 1, saved_bytes: 4, ring_bytes: 0 };
        assert_eq!(refresh(8).unwrap().settings(), Ok(first));

        fs::rename(&mount, &detached).unwrap(); // synthetic ancestor loss; no mount/device access
        let gone = refresh(12).unwrap();
        assert_eq!(gone.settings(), Err(USAGE_PROBE_UNAVAILABLE)); // neither stale 4 nor measured 0
        assert_eq!(gone.inventory, zero); // underlying quota inventory is unchanged
        assert!(!mount.exists());

        fs::create_dir(&mount).unwrap();
        fs::write(&data, b"not a directory").unwrap();
        assert_eq!(refresh(16), Err(USAGE_PROBE_UNAVAILABLE)); // a non-directory is never measured zero
        fs::rename(&mount, sandbox.path().join("wrong-kind")).unwrap();
        fs::rename(&detached, &mount).unwrap();
        fs::write(root.join("a.mp4"), b"12").unwrap();
        assert_eq!(refresh(20).unwrap().settings(), Ok(RecordingUsage { saved_bytes: 2, ..first }));
    }

    #[test]
    fn w07_recording_usage_counts_only_local_saved_clips_and_ring_fragments() {
        let dir=tempfile::tempdir().unwrap();
        let root=dir.path().join("saved");
        assert_eq!(recording_usage(&root).unwrap(),RecordingUsage::default());
        assert!(!root.exists());
        let ring=root.join(RING_SUBDIR_NAME).join("session-test");
        fs::create_dir_all(&ring).unwrap();
        fs::write(root.join("a.mp4"),b"1234").unwrap();
        fs::write(root.join(".hidden.mp4"),b"123456").unwrap();
        fs::write(root.join("ignored.txt"),b"123456789").unwrap();
        fs::write(ring.join("ring_123_0001.ts"),b"123").unwrap();
        fs::write(ring.join("ignore.ts"),b"12").unwrap();
        assert_eq!(recording_usage(&root).unwrap(),RecordingUsage{saved_count:1,saved_bytes:4,ring_bytes:3});
    }

    #[test]
    fn config_disk_roundtrip_and_corrupt_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("recording.json");

        // Missing file -> defaults.
        assert_eq!(load_config_from(&cfg_path), RecordingConfig::default());

        // Round-trip clamps out-of-range values before writing.
        let raw_cfg = RecordingConfig {
            mode: RecordingMode::Background,
            buffer_minutes: 250,
            quality: RecordingQuality::High,
            max_height: 720,
            max_storage_gb: 0,
            ..Default::default()
        };
        save_config_to(&cfg_path, &raw_cfg).unwrap();
        let loaded = load_config_from(&cfg_path);
        assert_eq!(loaded.mode, RecordingMode::Background);
        assert_eq!(loaded.buffer_minutes, MAX_BUFFER_MINUTES);
        assert_eq!(loaded.quality, RecordingQuality::High);
        assert_eq!(loaded.max_height, 720);
        assert_eq!(loaded.max_storage_gb, MIN_STORAGE_GB);

        // Corrupt JSON -> safe default fallback.
        fs::write(&cfg_path, b"{not-valid-json").unwrap();
        assert_eq!(load_config_from(&cfg_path), RecordingConfig::default());
    }

    #[test]
    fn quota_pruning_deletes_oldest_clips_first_in_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let c1 = dir.path().join("clip_01.mp4");
        let c2 = dir.path().join("clip_02.mp4");
        let c3 = dir.path().join("clip_03.mp4");
        let ignored = dir.path().join("notes.txt");

        fs::write(&c1, vec![b'a'; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&c2, vec![b'b'; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&c3, vec![b'c'; 100]).unwrap();
        fs::write(&ignored, vec![b'x'; 500]).unwrap();

        // Allow 180 bytes of clips -> must prune clip_01 and clip_02, keeping clip_03 & notes.txt.
        let pruned = prune_storage_quota(dir.path(), 180).unwrap();
        assert_eq!(pruned, 2);
        assert!(!c1.exists());
        assert!(!c2.exists());
        assert!(c3.exists());
        assert!(ignored.exists());
    }

    #[test]
    fn w26b_partial_ring_render_never_publishes_or_leaves_work_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let out = root.join("test.mp4");
        for abort in [true, false] {
            let result = publish_replay_in(root, &out, 12, |work, stage| {
                fs::write(work.join("snapshot.ts"), b"segment").unwrap();
                fs::write(stage, b"incomplete").unwrap();
                if abort { Err("interrupted") } else { Ok(()) }
            });
            assert!(result.is_err());
            assert_eq!(fs::read_dir(root).unwrap().count(), 0);
        }
        fs::write(&out, b"already published").unwrap();
        assert!(publish_replay_in(root, &out, 12, |_, _| Err("aborted")).is_err());
        assert_eq!(fs::read(&out).unwrap(), b"already published");
    }

    #[test]
    fn w26b_snapshot_is_frozen_and_rejects_duplicate_destination() {
        let root = tempfile::tempdir().unwrap();
        let ring = root.path().join("ring");
        let work = root.path().join("work");
        fs::create_dir(&ring).unwrap(); fs::create_dir(&work).unwrap();
        let seg = ring.join("ring_123_000005.ts");
        fs::write(&seg, b"closed frame").unwrap();
        let snapshot = snapshot_ring_segment(&seg, &ring, &work).unwrap();
        fs::write(&seg, b"next turn").unwrap();
        assert_eq!(fs::read(&snapshot).unwrap(), b"closed frame");
        assert!(snapshot_ring_segment(&seg, &ring, &work).is_err());
        assert!(snapshot_ring_segment(&seg, root.path(), &work).is_err());
    }

    #[test]
    fn w26b_wait_retries_interrupt_and_propagates_terminal_error() {
        let mut calls = 0;
        let result = wait_through_interrupt(|| {
            calls += 1;
            if calls < 3 { Err(io::ErrorKind::Interrupted.into()) } else { Ok(42) }
        }).unwrap();
        assert_eq!((calls, result), (3, 42));
        assert_eq!(wait_through_interrupt::<()>(|| Err(io::ErrorKind::InvalidInput.into()))
            .unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn g17_09_trim_clip_local_atomic_export_preserves_source_bytes_and_cleans_on_failure() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path();
        let source = root.join("aurora_clip_42_100.mp4");
        // Minimal three-second movie header for the same reader as the gallery.
        let mut movie = Vec::new();
        movie.extend_from_slice(&36_u32.to_be_bytes()); movie.extend_from_slice(b"moov");
        movie.extend_from_slice(&28_u32.to_be_bytes()); movie.extend_from_slice(b"mvhd");
        for field in [0_u32, 0, 0, 1000, 3000] { movie.extend_from_slice(&field.to_be_bytes()); }
        fs::write(&source, &movie).unwrap();
        let total_ms = trim_duration_ms(&source).unwrap();
        assert_eq!(total_ms, 3000);
        let total = u32::try_from(total_ms / 1000).unwrap();
        for (a, b) in [(-1, 1), (0, -1), (1, 1), (2, 1), (2, 4), (3, 4), (0, i64::MAX)] {
            assert!(ClipTrimRange::checked(a, b, total).is_none(), "{a}..{b}");
        }
        assert_eq!(ClipTrimRange::checked(2, 3, total).unwrap().duration_secs(), 1);
        let stamp = TrimSourceStamp::read(&source).unwrap();
        let target = root.join("aurora_clip_42_100_trim_1_2.mp4");
        use sha2::{Digest, Sha256};
        let original_hash = Sha256::digest(fs::read(&source).unwrap());
        let pending = || fs::read_dir(root).unwrap().filter_map(Result::ok).any(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with(".trim-") || name.ends_with(".tmp")
        });
        use std::io::Write;
        let partial = |mut f: fs::File| {
            f.write_all(b"partial").unwrap();
            Err(i18n::t!("FFmpeg could not export the clip"))
        };
        assert_eq!(export_trim_in(root, &source, stamp, &target, partial),
            Err(i18n::t!("FFmpeg could not export the clip")));
        assert!(!pending() && !target.exists());
        assert_eq!(export_trim_in(root, &source, stamp, &target, |_| Ok(())),
            Err(i18n::t!("Trim produced an empty clip")));
        assert!(!pending() && !target.exists());
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), original_hash);
        let header_only = |mut f: fs::File| { f.write_all(&movie).unwrap(); Ok(()) };
        assert!(export_trim_in(root, &source, stamp, &target, header_only).is_err());
        assert!(!pending() && !target.exists());
        let mut payload = b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00".to_vec();
        payload.extend_from_slice(&movie);
        payload.extend_from_slice(b"\x00\x00\x00\x09mdatX");
        let replay = root.join("replay.mp4");
        let render_replay = |_: &Path, stage: &Path| {
            fs::write(stage, &payload).unwrap();
            Ok(())
        };
        publish_replay_in(root, &replay, 3, render_replay).unwrap();
        assert!(publish_replay_in(root, &replay, 3, render_replay).is_err());
        assert_eq!(fs::read(replay).unwrap(), payload);
        let render = |mut f: fs::File| { f.write_all(&payload).unwrap(); Ok(()) };
        assert!(export_trim_in(root, &source, stamp, &source, render).is_err());
        fs::write(&target, b"existing sibling").unwrap();
        assert!(export_trim_in(root, &source, stamp, &target, render).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"existing sibling");
        assert!(!pending());
        let other = root.join("new.mp4");
        assert_eq!(export_trim_in(root, &source, stamp, &other, render), Ok(other.clone()));
        assert_eq!(fs::read(&other).unwrap(), payload);
        assert!(!pending());
        assert_eq!(fs::read(&source).unwrap(), movie);
        assert_eq!(TrimSourceStamp::read(&source).unwrap(), stamp);
        assert_eq!(Sha256::digest(fs::read(&source).unwrap()), original_hash);
        #[cfg(unix)]
        {
            let link = root.join("link.mp4");
            std::os::unix::fs::symlink(&source, &link).unwrap();
            assert!(stamp.checked_output(&source, &link).is_err());
            assert!(TrimSourceStamp::read(&link).is_err());
            assert!(export_trim_in(root, &source, stamp, &link, render).is_err());
            assert!(!pending());
            assert_eq!(fs::read(&source).unwrap(), movie);
        }
    }

    #[test]
    fn w52_trim_filename_preserves_millisecond_suffix_and_utf8_component_budget() {
        let whole = ClipTrimRangeMs { start_ms: 1000, end_ms: 2000 };
        assert_eq!(trimmed_filename("aurora_clip_42_100", whole, None),
            "aurora_clip_42_100_trim_1_2.mp4");
        assert_eq!(trimmed_filename("aurora_clip_42_100", whole, Some(123)),
            "aurora_clip_42_100_trim_1_2_123.mp4");
        let range = ClipTrimRangeMs { start_ms: 1234, end_ms: 4321 };
        let suffix = "_trim_1.234_4.321.mp4";
        let budget = TRIM_FILENAME_BYTES - suffix.len();
        let exact = "x".repeat(budget);
        assert_eq!(trimmed_filename(&exact, range, None), format!("{exact}{suffix}"));
        assert_eq!(trimmed_filename(&format!("{exact}x"), range, None).len(), TRIM_FILENAME_BYTES);
        // The next scalar crosses the boundary: keep the maximal whole
        // UTF-8 prefix, never slice the character or shorten the range.
        let prefix = "x".repeat(budget-1);
        let long = format!("{prefix}界tail");
        let name = trimmed_filename(&long, range, None);
        assert_eq!(name, format!("{prefix}{suffix}"));
        assert_eq!(name.len(), TRIM_FILENAME_BYTES-1);
        let wide = "🎮界é".repeat(80);
        let max = ClipTrimRangeMs { start_ms: ClipTrimRangeMs::MAX_MS-1,
            end_ms: ClipTrimRangeMs::MAX_MS };
        let complete = format!("_trim_{}_{}_{}.mp4", trim_seconds_text(max.start_ms),
            trim_seconds_text(max.end_ms), u64::MAX);
        let output = trimmed_filename(&wide, max, Some(u64::MAX));
        let kept = output.strip_suffix(&complete).expect("full exact range, sequence and extension");
        assert!(wide.starts_with(kept) && output.len() <= TRIM_FILENAME_BYTES);
        let next = wide[kept.len()..].chars().next().unwrap();
        assert!(output.len()+next.len_utf8() > TRIM_FILENAME_BYTES);
    }

    #[test]
    fn w52_trim_repeated_long_clips_keep_newest_interval_and_distinct_collision_suffix() {
        let mut stem = "界🎮".repeat(35); // 245 bytes, valid original component with .mp4
        for i in 0..40_u64 {
            let range = ClipTrimRangeMs { start_ms: i*1000+7, end_ms: i*1000+888 };
            let suffix = format!("_trim_{}_{}.mp4", trim_seconds_text(range.start_ms),
                trim_seconds_text(range.end_ms));
            let name = trimmed_filename(&stem, range, None);
            assert!(name.ends_with(&suffix) && name.len() <= TRIM_FILENAME_BYTES);
            let alternate = trimmed_filename(&stem, range, Some(i));
            assert_ne!(name, alternate);
            assert!(alternate.ends_with(&format!("_trim_{}_{}_{i}.mp4",
                trim_seconds_text(range.start_ms), trim_seconds_text(range.end_ms))));
            assert!(alternate.len() <= TRIM_FILENAME_BYTES);
            stem = Path::new(&name).file_stem().unwrap().to_str().unwrap().to_owned();
        }
    }

    #[test]
    fn w52_trim_long_sibling_collisions_and_late_link_never_clobber_source() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let stem = "界".repeat(83);
        let source = root.join(format!("{stem}.mp4"));
        let range = ClipTrimRangeMs {start_ms:1234,end_ms:4321};
        fs::write(&source,b"synthetic original bytes").unwrap();
        let stamp=TrimSourceStamp::read(&source).unwrap();
        let first=trimmed_output_path(root,&source,range).unwrap();
        assert_eq!(first.parent(),Some(root));
        assert_ne!(first,source);
        assert!(first.file_name().unwrap().to_str().unwrap().len()<=TRIM_FILENAME_BYTES);
        assert!(first.file_name().unwrap().to_str().unwrap().ends_with("_trim_1.234_4.321.mp4"));
        fs::write(&first,b"existing synthetic sibling").unwrap();
        let next=trimmed_output_path(root,&source,range).unwrap();
        assert_ne!(next,first);
        assert_ne!(next,source);
        assert_eq!(next.parent(),Some(root));
        let name=next.file_name().unwrap().to_str().unwrap();
        assert!(name.len()<=TRIM_FILENAME_BYTES);
        let seq=name.strip_suffix(".mp4").unwrap().rsplit_once('_').unwrap();
        assert!(seq.0.ends_with("_trim_1.234_4.321") && seq.1.parse::<u64>().is_ok());
        assert_eq!(fs::read(&first).unwrap(),b"existing synthetic sibling");
        // The chosen vacant name can still be occupied before publication.
        // The actual no-clobber publisher must refuse that exact target.
        #[cfg(unix)]
        std::os::unix::fs::symlink(&source,&next).unwrap();
        #[cfg(not(unix))]
        fs::write(&next,b"late synthetic sibling").unwrap();
        let after=trimmed_output_path(root,&source,range).unwrap();
        assert_ne!(after,next);
        assert_ne!(after,first);
        let mut staged=tempfile::NamedTempFile::new_in(root).unwrap();
        use std::io::Write;
        staged.write_all(b"synthetic output bytes").unwrap();
        staged.as_file().sync_all().unwrap();
        assert!(publish_trim(staged,&source,stamp,&next).is_err());
        #[cfg(unix)]
        assert_eq!(fs::read_link(&next).unwrap(),source);
        #[cfg(not(unix))]
        assert_eq!(fs::read(&next).unwrap(),b"late synthetic sibling");
        assert_eq!(TrimSourceStamp::read(&source).unwrap(),stamp);
        assert_eq!(fs::read(&source).unwrap(),b"synthetic original bytes");
        assert_eq!(fs::read(&first).unwrap(),b"existing synthetic sibling");
    }

    #[test]
    fn trim_demuxer_and_private_replay_inputs_preserve_the_source() {
        assert!(TRIM_FORMATS.split(',').any(|f| f == "mpegts"));
        assert!(!TRIM_FORMATS.split(',').any(|f| matches!(f, "concat" | "hls")));
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let session = root.join(RING_SUBDIR_NAME).join("session-ab12");
        fs::create_dir_all(&session).unwrap();
        for source in [root.join("clip.ts"), root.join("clip.mp4"), root.join("clip.mkv"),
                       session.join("ring_1700000000_000011.ts")] {
            fs::write(&source, b"untouched").unwrap();
            let checked = validate_trim_source(root, &source).unwrap();
            let result = trimmed_output_path(root, &checked, ClipTrimRange { start_secs: 0, end_secs: 1 }.into()).unwrap();
            assert_eq!(result.parent(), Some(root));
            assert_ne!(result, source);
            assert_eq!(result.extension().unwrap(), "mp4");
            assert_eq!(fs::read(&source).unwrap(), b"untouched");
        }
        for source in [session.join("other.ts"), root.join("not-a-session/ring_1_1.ts"),
                       root.join(".ring/session-ab12/../session-ab12/ring_1_1.ts")] {
            assert!(validate_trim_source(root, &source).is_err());
        }
        assert!(!is_supported_clip_extension(Path::new("clip.ts")), "do not broaden quota pruning");
    }


    #[test]
    fn w52_capture_status_local_fixed_reasons_and_private_unknown_are_separate() {
        let expected = [
            "Approved game recording backend is unavailable",
            "Game audio authorization unavailable",
            "Game audio recording failed",
            "Rebuilding game audio. Saving needs a new complete 30-second window.",
            "Game audio output changed. Restore it and review recording again, or choose video only.",
            "Game audio is muted. Unmute it and review recording again, or choose video only.",
            "No first approved recording frame",
            "Recording source unavailable",
            "Recording storage limit reached",
            "Replay capture ended unsuccessfully",
            "Replay has no live frame timeline yet",
            "Replay source crossed suspend or wake generation",
            "Replay stopped: storage quota or segment integrity error",
            "Unable to start replay capture worker",
            "Unable to start replay stop worker",
            RECORDING_VOLUME_FULL,
            RECORDING_FILESYSTEM_QUOTA,
            RECORDING_VOLUME_READ_ONLY,
            RECORDING_VOLUME_MISSING,
            RECORDING_VOLUME_PERMISSION_DENIED,
            RECORDING_VOLUME_IO_ERROR,
        ];
        for lang in i18n::Lang::ALL {
            for key in expected {
                for kind in [CaptureStatusKind::Unavailable, CaptureStatusKind::SaveFailure, CaptureStatusKind::ReplayFailure] {
                    assert_eq!(capture_reason_key(key, kind), key);
                    let shown = capture_reason_for_language(key, kind, lang);
                    assert_eq!(shown, i18n::tr_for_language(lang, key));
                    if lang != i18n::Lang::English { assert_ne!(shown, key, "missing signed translation: {key}"); }
                }
                let state = RecordingState::Unavailable { reason: key };
                let before = state.clone();
                assert_eq!(recording_state_label(&state, lang), i18n::tr_for_language(lang, key));
                assert_eq!(state, before);
            }
            // Unknown backend diagnostic containing a known phrase remains
            // unknown; neither the path nor the raw remainder is UI copy.
            let private = "Recording storage limit reached: fixture/private/account/path";
            for (kind, key) in [
                (CaptureStatusKind::Unavailable, "Recording source unavailable"),
                (CaptureStatusKind::SaveFailure, "Recording save not confirmed"),
                (CaptureStatusKind::ReplayFailure, "Replay capture ended unsuccessfully"),
            ] {
                let shown = capture_reason_for_language(private, kind, lang);
                assert_eq!(shown, i18n::tr_for_language(lang, key));
                assert!(!shown.contains("fixture/private"));
            }
            let already_localized = i18n::tr_for_language(i18n::Lang::Spanish, "Checking recording support");
            assert_eq!(capture_reason_for_language(already_localized, CaptureStatusKind::Unavailable, lang),
                i18n::tr_for_language(lang, "Checking recording support"));
            assert_eq!(capture_reason_for_language("Recording authorization expired", CaptureStatusKind::Unavailable, lang),
                i18n::tr_for_language(lang, "Recording authorization cancelled or expired"));
            assert_eq!(capture_reason_for_language("Waiting for the approved game stream", CaptureStatusKind::Unavailable, lang),
                i18n::tr_for_language(lang, "No first approved recording frame"));
            for (reason,key) in [
                ("Replay is rebuilding continuous game audio","Rebuilding game audio. Saving needs a new complete 30-second window."),
                ("game playback changed audio output","Game audio output changed. Restore it and review recording again, or choose video only."),
                ("game playback is muted","Game audio is muted. Unmute it and review recording again, or choose video only."),
            ] {
                assert_eq!(capture_reason_for_language(reason,CaptureStatusKind::Unavailable,lang),
                    i18n::tr_for_language(lang,key));
            }
            for (state, key) in [(RecordingState::Idle, "Idle"), (RecordingState::Saving, "Saving"),
                (RecordingState::Recording { started_unix_secs: 12, app_id: Some(5) }, "Recording")] {
                let before = state.clone();
                assert_eq!(recording_state_label(&state, lang), i18n::tr_for_language(lang, key));
                assert_eq!(state, before);
            }
        }
    }

    #[test]
    fn trim_errors_resolve_in_each_requested_language() {
        const TEST_LANG: &str = "AURORA_TEST_TRIM_LANGUAGE";
        if let Some(code) = std::env::var_os(TEST_LANG) {
            let lang = i18n::Lang::from_code(code.to_str().unwrap()).unwrap();
            i18n::set_language(lang);
            let range = ClipTrimRange { start_secs: 2, end_secs: 1 };
            assert_eq!(RecordingManager::trim_clip_local(Path::new("unused"), range),
                Err(i18n::t!("Trim start must be earlier than trim end")));
            assert_eq!(validate_clip_file(Path::new("relative.mp4"), true), Err(i18n::t!("Clip path must be absolute")));
            let caps = BackendCaps { unavailable_reason: BackendUnavailableReason::MissingPipeWirePlugin, ..Default::default() };
            assert_eq!(caps.unavailable_reason_text(), i18n::t!("Recording unavailable: GStreamer pipewiresrc plugin not installed"));
            return;
        }
        // i18n::set_language is process-global. Keep unrelated parallel tests in their original locale.
        for lang in ["en", "zh-CN", "es", "fr", "ru"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["trim_errors_resolve_in_each_requested_language", "--test-threads=1"])
                .env(TEST_LANG, lang).output().unwrap();
            assert!(
                output.status.success(),
                "failed for {lang}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn trim_clip_local_rejects_invalid_range_and_symlink_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let real_clip = dir.path().join("real.mp4");
        fs::write(&real_clip, b"fake-mp4-content").unwrap();

        // Invalid ranges (start >= end).
        assert!(
            RecordingManager::trim_clip_local(&real_clip, ClipTrimRange { start_secs: 10, end_secs: 10 }).is_err()
        );
        assert!(
            RecordingManager::trim_clip_local(&real_clip, ClipTrimRange { start_secs: 15, end_secs: 5 }).is_err()
        );

        // Parent directory traversal component.
        let traversal = dir.path().join("sub").join("..").join("real.mp4");
        assert!(
            RecordingManager::trim_clip_local(&traversal, ClipTrimRange { start_secs: 0, end_secs: 5 }).is_err()
        );

        // Symlink rejection on Unix.
        #[cfg(unix)]
        {
            let link = dir.path().join("link.mp4");
            std::os::unix::fs::symlink(&real_clip, &link).unwrap();
            assert!(
                RecordingManager::trim_clip_local(&link, ClipTrimRange { start_secs: 0, end_secs: 5 }).is_err()
            );

            let linked_dir = dir.path().join("linked_dir");
            let sub = dir.path().join("sub_real");
            fs::create_dir_all(&sub).unwrap();
            let nested = sub.join("nested.mp4");
            fs::write(&nested, b"fake-mp4-nested").unwrap();
            std::os::unix::fs::symlink(&sub, &linked_dir).unwrap();
            assert!(
                RecordingManager::trim_clip_local(
                    &linked_dir.join("nested.mp4"),
                    ClipTrimRange { start_secs: 0, end_secs: 5 }
                )
                .is_err()
            );
        }
    }

    #[test]
    fn m29x_resolved_trim_source_duration_handles_owned_fallback_and_bounds() {
        assert_eq!(RecordingManager::resolved_trim_source_duration_ms(None, Some(4_500)), Some(4_500));
        assert_eq!(RecordingManager::resolved_trim_source_duration_ms(Some(10_000), Some(4_500)), Some(4_500));
        assert_eq!(RecordingManager::resolved_trim_source_duration_ms(Some(3_000), Some(4_500)), Some(3_000));
        assert_eq!(RecordingManager::resolved_trim_source_duration_ms(None, Some(0)), None);
        assert_eq!(RecordingManager::resolved_trim_source_duration_ms(Some(5_000), Some(0)), None);
        assert_eq!(RecordingManager::resolved_trim_source_duration_ms(None, None), None);
        assert_eq!(RecordingManager::resolved_trim_source_duration_ms(Some(0), None), None);
        assert_eq!(RecordingManager::resolved_trim_source_duration_ms(Some(5_000), None), Some(5_000));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m29x_trim_owned_mkv_missing_info_duration_falls_back_to_verified_receipt() {
        use std::os::unix::fs::PermissionsExt;
        fn synthetic_ebml_mkv(duration_ms: Option<u64>) -> Vec<u8> {
            let mut info = vec![0x2A, 0xD7, 0xB1, 0x83, 0x0F, 0x42, 0x40];
            if let Some(ms) = duration_ms {
                info.extend_from_slice(&[0x44, 0x89, 0x88]);
                info.extend_from_slice(&(ms as f64).to_be_bytes());
            }
            let mut segment = vec![0x15, 0x49, 0xA9, 0x66, 0x80 | (info.len() as u8)];
            segment.extend_from_slice(&info);
            let mut bytes = vec![
                0x1A, 0x45, 0xDF, 0xA3, 0x80,
                0x18, 0x53, 0x80, 0x67, 0x80 | (segment.len() as u8),
            ];
            bytes.extend_from_slice(&segment);
            bytes
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let scope = RecordingScope { account: 9, app_id: 42, session: 7, output: "synthetic".into() };
        let quota = PublicationQuota::new(root.to_owned(), Arc::new(AtomicU64::new(1 << 20)), 1 << 20, 1 << 20);
        let permit = PublicationPermit::new();

        // 1. Owned fallback MKV missing EBML Info.Duration + SHA-256 verified receipt.
        let mkv_missing = root.join("aurora_clip_42_1000_0.mkv");
        fs::write(&mkv_missing, synthetic_ebml_mkv(None)).unwrap();
        fs::set_permissions(&mkv_missing, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            local::media_manager::clip_trim_limit_ms(&mut fs::File::open(&mkv_missing).unwrap()),
            None
        );
        let asset_missing = persist_published_asset(root, &scope, 701, &mkv_missing, 4_500).unwrap();
        let stamp_missing = TrimSourceStamp::read(&mkv_missing).unwrap();
        let published = OnceLock::new();
        assert_eq!(
            RecordingManager::trim_clip_in_root(
                root,
                &mkv_missing,
                stamp_missing,
                ClipTrimRangeMs { start_ms: 0, end_ms: 4_501 },
                Some((&asset_missing, 702, &permit, &quota, &published)),
                || true,
            ),
            Err(i18n::t!("Trim end exceeds source duration"))
        );
        let admitted_err = RecordingManager::trim_clip_in_root(
            root,
            &mkv_missing,
            stamp_missing,
            ClipTrimRangeMs { start_ms: 500, end_ms: 4_500 },
            Some((&asset_missing, 703, &permit, &quota, &published)),
            || true,
        )
        .unwrap_err();
        assert_ne!(admitted_err, i18n::t!("Duration unknown"));
        assert_ne!(admitted_err, i18n::t!("Trim end exceeds source duration"));

        // 2. Owned MKV whose container Info.Duration (10_000 ms) exceeds receipt (4_500 ms).
        let mkv_longer = root.join("aurora_clip_42_1000_1.mkv");
        fs::write(&mkv_longer, synthetic_ebml_mkv(Some(10_000))).unwrap();
        fs::set_permissions(&mkv_longer, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            local::media_manager::clip_trim_limit_ms(&mut fs::File::open(&mkv_longer).unwrap()),
            Some(10_000)
        );
        let asset_longer = persist_published_asset(root, &scope, 704, &mkv_longer, 4_500).unwrap();
        let stamp_longer = TrimSourceStamp::read(&mkv_longer).unwrap();
        assert_eq!(
            RecordingManager::trim_clip_in_root(
                root,
                &mkv_longer,
                stamp_longer,
                ClipTrimRangeMs { start_ms: 0, end_ms: 4_501 },
                Some((&asset_longer, 705, &permit, &quota, &published)),
                || true,
            ),
            Err(i18n::t!("Trim end exceeds source duration"))
        );
        let bounded_err = RecordingManager::trim_clip_in_root(
            root,
            &mkv_longer,
            stamp_longer,
            ClipTrimRangeMs { start_ms: 0, end_ms: 4_500 },
            Some((&asset_longer, 706, &permit, &quota, &published)),
            || true,
        )
        .unwrap_err();
        assert_ne!(bounded_err, i18n::t!("Duration unknown"));
        assert_ne!(bounded_err, i18n::t!("Trim end exceeds source duration"));

        // 3. Unowned MKV missing EBML Info.Duration still fails with Duration unknown.
        assert_eq!(
            RecordingManager::trim_clip_in_root(
                root,
                &mkv_missing,
                stamp_missing,
                ClipTrimRangeMs { start_ms: 0, end_ms: 1_000 },
                None,
                || true,
            ),
            Err(i18n::t!("Duration unknown"))
        );
    }

    #[test]
    fn unavailable_backend_fallback_transitions_cleanly_without_panic() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            dir.path().join("recordings"),
            BackendCaps {
                recorder: None,
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        assert!(!mgr.is_recording());
        assert_eq!(mgr.elapsed_secs(1000), 0);
        assert!(matches!(mgr.state(), RecordingState::Unavailable { .. }));

        let err = mgr.start_manual(Some(730), 1000).unwrap_err();
        assert_eq!(err, i18n::t!("Recording backend unavailable on this device"));
        assert!(!mgr.is_recording());
        assert!(matches!(mgr.state(), RecordingState::Unavailable { .. }));
        assert_eq!(mgr.stop_and_save().unwrap(), None);
        assert!(mgr.save_recent_clip(30, Some(730)).is_err());
    }

    #[test]
    fn clip_trim_range_and_formatting_helpers() {
        let r = ClipTrimRange { start_secs: 5, end_secs: 35 };
        assert!(r.is_valid());
        assert_eq!(r.duration_secs(), 30);
        assert!(!ClipTrimRange { start_secs: 30, end_secs: 30 }.is_valid());
        assert_eq!(format_duration_secs(65), "01:05");
        assert_eq!(format_duration_secs(3661), "1:01:01");
        assert_eq!(format_size_bytes(512), "512 B");
        assert_eq!(format_size_bytes(2048), "2 KB");
        assert_eq!(format_size_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn config_serde_default_is_backward_compatible() {
        let empty: RecordingConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, RecordingConfig::default());

        let partial: RecordingConfig =
            serde_json::from_str(r#"{"mode":"Background"}"#).unwrap();
        assert_eq!(partial.mode, RecordingMode::Background);
        assert_eq!(partial.buffer_minutes, DEFAULT_BUFFER_MINUTES);
        assert_eq!(partial.quality, RecordingQuality::Medium);
        assert_eq!(partial.max_height, 0);
        assert_eq!(partial.max_storage_gb, DEFAULT_STORAGE_GB);
    }

    #[test]
    fn segmented_ring_pruning_and_selection_enforce_bounds_and_ignore_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let ring = dir.path().join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ring).unwrap();

        let mut paths = Vec::new();
        for idx in 0..5 {
            let p = ring.join(format!("ring_1000_{idx:06}.ts"));
            fs::write(&p, vec![b's'; 128]).unwrap();
            std::thread::sleep(Duration::from_millis(12));
            paths.push(p);
        }
        // Hidden temp file and non-segment file must never be pruned or selected.
        let hidden = ring.join(".concat_1.txt");
        let note = ring.join("readme.txt");
        fs::write(&hidden, b"file 'a'\n").unwrap();
        fs::write(&note, b"keep").unwrap();

        // Keep at most 3 segments -> deletes oldest 2.
        let pruned = prune_ring_segments(&ring, 3).unwrap();
        assert_eq!(pruned, 2);
        assert!(!paths[0].exists());
        assert!(!paths[1].exists());
        assert!(paths[2].exists());
        assert!(paths[3].exists());
        assert!(paths[4].exists());
        assert!(hidden.exists());
        assert!(note.exists());

        // Select segments for 30s (ceil(30/15) + 1 = 3 segments) in chronological order.
        let selected = select_recent_ring_segments(&ring, 30);
        assert_eq!(selected, vec![paths[2].clone(), paths[3].clone(), paths[4].clone()]);

        // Quota prune to 200 bytes -> keeps only the newest segment (128 bytes).
        let quota_pruned = prune_ring_storage_quota(&ring, 200).unwrap();
        assert_eq!(quota_pruned, 2);
        assert!(!paths[2].exists());
        assert!(!paths[3].exists());
        assert!(paths[4].exists());
        assert!(hidden.exists());
    }

    #[test]
    fn non_blocking_stop_and_save_transitions_recording_saving_idle() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();
        let out_file = rec_dir.join("aurora_clip_70300_1700000000.mp4");
        fs::write(&out_file, b"mp4-placeholder").unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir,
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/bin/false"))),
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        // Simulate an active manual recording session.
        mgr.state = RecordingState::Recording {
            started_unix_secs: 1_700_000_000,
            app_id: Some(70300),
        };
        mgr.active_output = Some(out_file.clone());

        let t0 = std::time::Instant::now();
        let expected = mgr.stop_and_save().unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "stop_and_save must return non-blockingly"
        );
        assert_eq!(expected, Some(out_file.clone()));
        // Immediately after returning, manager is Saving or already Idle if worker beat us.
        assert!(matches!(
            mgr.state(),
            RecordingState::Saving | RecordingState::Idle
        ));

        mgr.wait_for_save_for_test(Duration::from_secs(2));
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert!(!mgr.is_saving());
        // A placeholder is not a verified recording on any platform.
        assert_eq!(mgr.last_completed_clip(), None);
        assert!(mgr.last_error().is_some());
        assert!(matches!(mgr.take_completed_save(), Some(Err(_))));
        assert_eq!(fs::read(&out_file).unwrap(), b"mp4-placeholder");
        assert_eq!(mgr.take_completed_save(), None);
    }

    #[test]
    fn non_blocking_save_recent_clip_transitions_and_records_error_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        let ring_dir = rec_dir.join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ring_dir).unwrap();
        fs::write(ring_dir.join("ring_1000_000001.ts"), b"fake-ts-chunk").unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir,
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/nonexistent/wf"))),
                ffmpeg: Some(PathBuf::from("/nonexistent/ffmpeg-missing")),
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        assert_eq!(mgr.state(), RecordingState::Idle);

        let t0 = std::time::Instant::now();
        mgr.config.mode = RecordingMode::Manual;
        let fake = mgr.recordings_dir.as_ref().unwrap().join(".test.part.mkv");
        fs::write(&fake, b"synthetic").unwrap();
        mgr.active_staging = Some(fake);
        let queued_path = mgr.save_recent_clip_fixture(30, Some(70300)).unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "save_recent_clip must return non-blockingly"
        );
        assert!(queued_path.to_string_lossy().contains("aurora_replay_70300_"));

        mgr.wait_for_save_for_test(Duration::from_secs(2));
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert!(!mgr.is_saving());
        assert!(mgr.last_error().is_some());
        assert!(matches!(mgr.take_completed_save(), Some(Err(_))));
    }

    #[test]
    fn async_save_completion_syncs_saving_to_idle_and_preserves_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        let ring_dir = rec_dir.join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ring_dir).unwrap();
        let out_file = rec_dir.join("aurora_clip_70300_1700000123.mp4");
        fs::write(&out_file, b"mp4-placeholder").unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir,
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/bin/false"))),
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        mgr.config.mode = RecordingMode::Background;
        mgr.state = RecordingState::Saving;
        {
            let mut guard = mgr.async_save.lock().unwrap();
            guard.in_flight = 1;
            guard.last_error = None;
        }

        // While worker is still in flight, sync_async_state() must not transition early.
        mgr.sync_async_state();
        assert_eq!(mgr.state, RecordingState::Saving);

        // Simulate lock-order-safe worker completion:
        // 1. record_async_save_outcome acquires and fully drops `async_save`.
        // 2. sync_async_state acquires manager first, then `async_save`.
        let async_save = Arc::clone(&mgr.async_save);
        record_async_save_outcome(&async_save, Ok(Some(out_file.clone())));
        mgr.sync_async_state();

        // Internal state must now be Idle (not merely masked by `state()` getter),
        // while pending_delivery remains intact for Media Gallery's `take_completed_save()`.
        assert_eq!(mgr.state, RecordingState::Idle);
        assert!(!mgr.is_saving());
        assert_eq!(mgr.last_completed_clip(), Some(out_file.clone()));
        assert_eq!(mgr.last_error(), None);
        assert_eq!(mgr.take_completed_save(), Some(Ok(out_file)));
        assert_eq!(mgr.take_completed_save(), None);

        // Error completion also transitions Saving -> Idle and preserves the error delivery.
        mgr.state = RecordingState::Saving;
        {
            let mut guard = mgr.async_save.lock().unwrap();
            guard.in_flight = 1;
        }
        record_async_save_outcome(&async_save, Err("Failed to finalize recording"));
        mgr.sync_async_state();

        assert_eq!(mgr.state, RecordingState::Idle);
        assert!(!mgr.is_saving());
        assert_eq!(mgr.last_error(), Some("Failed to finalize recording"));
        assert_eq!(
            mgr.take_completed_save(),
            Some(Err("Failed to finalize recording"))
        );
        assert_eq!(mgr.take_completed_save(), None);
    }

    #[test]
    fn detect_backends_odin3_missing_pipewiresrc_short_circuits() {
        let mut probed = Vec::new();
        let caps = detect_backends_with(
            |bin| match bin {
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                "gst-inspect-1.0" => Some(PathBuf::from("/usr/bin/gst-inspect-1.0")),
                "ffmpeg" => Some(PathBuf::from("/usr/bin/ffmpeg")),
                _ => None,
            },
            |_, elem| {
                probed.push(elem.to_string());
                matches!(elem, "videoconvert" | "x264enc" | "matroskamux" | "mp4mux" | "filesink")
            },
            |_| None,
            true,
            false,
            true,
        );
        assert_eq!(caps.recorder, None);
        assert_eq!(
            caps.unavailable_reason,
            BackendUnavailableReason::MissingPipeWirePlugin
        );
        assert_eq!(probed, vec!["pipewiresrc"]);

        let dir = tempfile::tempdir().unwrap();
        let expected_reason = caps.unavailable_reason_text();
        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            dir.path().join("recordings"),
            caps,
        );
        assert_eq!(
            mgr.state(),
            RecordingState::Unavailable {
                reason: expected_reason,
            }
        );
        assert_eq!(mgr.reconcile_early_exit(), None);
        assert_eq!(
            mgr.state(),
            RecordingState::Unavailable {
                reason: expected_reason,
            }
        );
        assert_eq!(mgr.start_manual(Some(730), 1000), Err(expected_reason));
    }

    #[test]
    fn detect_backends_requires_gst_inspect_alongside_gst_launch() {
        let mut inspect_called = false;
        let caps = detect_backends_with(
            |bin| match bin {
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                _ => None,
            },
            |_, _| {
                inspect_called = true;
                true
            },
            |_| None,
            true,
            false,
            true,
        );
        assert_eq!(caps.recorder, None);
        assert_eq!(caps.unavailable_reason, BackendUnavailableReason::Generic);
        assert!(!inspect_called);
    }

    #[test]
    fn pipewire_elements_without_a_selected_screen_do_not_enable_capture() {
        let caps_with_ffmpeg = detect_backends_with(
            |bin| match bin {
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                "gst-inspect-1.0" => Some(PathBuf::from("/usr/bin/gst-inspect-1.0")),
                "ffmpeg" => Some(PathBuf::from("/usr/bin/ffmpeg")),
                _ => None,
            },
            |_, elem| {
                matches!(
                    elem,
                    "pipewiresrc" | "videoconvert" | "x264enc" | "matroskamux" | "filesink"
                )
            },
            |_| None,
            true,
            false,
            true,
        );
        assert_eq!(caps_with_ffmpeg.unavailable_reason, BackendUnavailableReason::PortalSelectionRequired);
        assert_eq!(
            caps_with_ffmpeg.recorder,
            None
        );

        let caps_without_ffmpeg = detect_backends_with(
            |bin| match bin {
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                "gst-inspect-1.0" => Some(PathBuf::from("/usr/bin/gst-inspect-1.0")),
                _ => None,
            },
            |_, elem| {
                matches!(
                    elem,
                    "pipewiresrc" | "videoconvert" | "x264enc" | "mp4mux" | "filesink"
                )
            },
            |_| None,
            true,
            false,
            true,
        );
        assert_eq!(
            caps_without_ffmpeg.recorder,
            None
        );
    }

    #[test]
    fn detect_backends_wf_recorder_sway_vs_kwin_and_desktop_parsing() {
        assert!(is_non_wlroots_desktop("KDE"));
        assert!(is_non_wlroots_desktop("KDE:plasma"));
        assert!(is_non_wlroots_desktop("ubuntu:GNOME"));
        assert!(!is_non_wlroots_desktop("sway"));
        assert!(!is_non_wlroots_desktop("Hyprland"));

        let sway_caps = detect_backends_with(
            |bin| match bin {
                "wf-recorder" => Some(PathBuf::from("/usr/bin/wf-recorder")),
                _ => None,
            },
            |_, _| false,
            |_| None,
            true,
            true,
            false,
        );
        assert_eq!(
            sway_caps.recorder,
            Some(RecorderBackend::WfRecorder(PathBuf::from(
                "/usr/bin/wf-recorder"
            )))
        );

        let kwin_caps = detect_backends_with(
            |bin| match bin {
                "wf-recorder" => Some(PathBuf::from("/usr/bin/wf-recorder")),
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                "gst-inspect-1.0" => Some(PathBuf::from("/usr/bin/gst-inspect-1.0")),
                _ => None,
            },
            |_, _| false,
            |_| None,
            true,
            false,
            true,
        );
        assert_eq!(kwin_caps.recorder, None);
        assert_eq!(
            kwin_caps.unavailable_reason,
            BackendUnavailableReason::UnsupportedCompositor
        );
    }

    #[test]
    fn native_is_last_wlroots_option_and_must_have_an_encoder() {
        let probe = |wl, sway, non_wlroots, verified| detect_backends_with(
            |bin| (bin == "ffmpeg").then(|| PathBuf::from("/usr/bin/ffmpeg")), |_, _| false,
            |_| verified, wl, sway, non_wlroots);
        assert!(matches!(probe(true, true, false, Some(VideoEncoder::Mpeg4)).recorder,
            Some(RecorderBackend::NativeGameCaptureFfmpeg { encoder: VideoEncoder::Mpeg4, .. })));
        for (wl, sway, other) in [(false, true, false), (true, false, true), (true, false, false)] {
            assert_eq!(probe(wl, sway, other, Some(VideoEncoder::Mpeg4)).recorder, None);
        }
        assert_eq!(probe(true, true, false, None).recorder, None);
        let list = " A..... libx264 not video\n V..... mpeg4 desc libx264\n V..... libopenh264\n V....D h264_v4l2m2m";
        assert_eq!(VideoEncoder::candidates(list).collect::<Vec<_>>(),
            vec![VideoEncoder::V4l2, VideoEncoder::OpenH264, VideoEncoder::Mpeg4]);
    }

    #[test]
    fn detect_backends_wl_screenrec_sway_fallback_when_wf_recorder_absent() {
        let caps = detect_backends_with(
            |bin| match bin {
                "wl-screenrec" => Some(PathBuf::from("/usr/bin/wl-screenrec")),
                _ => None,
            },
            |_, _| false,
            |_| None,
            true,
            true,
            false,
        );
        assert_eq!(
            caps.recorder,
            Some(RecorderBackend::WlScreenrec(PathBuf::from(
                "/usr/bin/wl-screenrec"
            )))
        );
    }

    #[test]
    fn overlapping_async_saves_keep_saving_until_all_in_flight_finish() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();
        let clip_a = rec_dir.join("aurora_replay_70300_1700000201.mp4");
        let clip_b = rec_dir.join("aurora_replay_70300_1700000202.mp4");
        fs::write(&clip_a, b"clip-a").unwrap();
        fs::write(&clip_b, b"clip-b").unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir,
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/bin/false"))),
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        mgr.state = RecordingState::Saving;
        {
            let mut guard = mgr.async_save.lock().unwrap();
            guard.in_flight = 2;
        }

        let async_save = Arc::clone(&mgr.async_save);
        record_async_save_outcome(&async_save, Ok(Some(clip_a)));
        mgr.sync_async_state();

        // One worker is still in flight -> must remain Saving.
        assert!(mgr.is_saving());
        assert_eq!(mgr.state, RecordingState::Saving);
        assert_eq!(mgr.state(), RecordingState::Saving);

        record_async_save_outcome(&async_save, Ok(Some(clip_b.clone())));
        mgr.sync_async_state();

        // All workers finished -> now transitions cleanly to Idle.
        assert!(!mgr.is_saving());
        assert_eq!(mgr.state, RecordingState::Idle);
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert_eq!(mgr.last_completed_clip(), Some(clip_b));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_early_exit_reconciles_to_idle_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir.clone(),
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/bin/true"))),
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );

        let child = std::process::Command::new("/bin/true")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn /bin/true");

        let out_path = rec_dir.join("early_exit_clip.mp4");
        let staging_path = rec_dir.join(".early_exit_clip.part.mkv");
        mgr.state = RecordingState::Recording {
            started_unix_secs: 1_700_000_000,
            app_id: Some(730),
        };
        mgr.active_output = Some(out_path);
        mgr.active_staging = Some(staging_path);
        {
            let mut guard = mgr.child.lock().unwrap();
            *guard = Some(Capture::External(child));
        }

        // Wait up to 1s for `/bin/true` to finish exiting before checking state.
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            if !matches!(mgr.state(), RecordingState::Recording { .. }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(
            mgr.state(),
            RecordingState::Unavailable {
                reason: capture_exited_reason(),
            }
        );
        assert!(!mgr.is_recording());
        assert_eq!(mgr.elapsed_secs(1_700_000_042), 0);

        // Reconciling clears stale handle/paths, transitions back to retryable Idle,
        // and returns the localized early-exit notice.
        assert_eq!(mgr.reconcile_early_exit(), Some(capture_exited_reason()));
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert!(mgr.active_output.is_none());
        assert!(mgr.active_staging.is_none());
        assert!(mgr.child.lock().unwrap().is_none());

        // Second call is idempotent and preserves Idle.
        assert_eq!(mgr.reconcile_early_exit(), None);
        assert_eq!(mgr.state(), RecordingState::Idle);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_finalize_manual_recording_worker_rejects_empty_or_missing_output() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();

        let missing_out = rec_dir.join("missing_clip.mp4");
        let child_missing = std::process::Command::new("/bin/true")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn /bin/true");
        let res_missing = finalize_manual_recording_worker(
            Some(Capture::External(child_missing)),
            None,
            Some(missing_out),
            Some(rec_dir.clone()),
            BYTES_PER_GIB,
            None,
        );
        assert_eq!(res_missing, Err("Recording produced no video data"));

        let empty_out = rec_dir.join("empty_clip.mp4");
        fs::write(&empty_out, b"").unwrap();
        let child_empty = std::process::Command::new("/bin/true")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn /bin/true");
        let res_empty = finalize_manual_recording_worker(
            Some(Capture::External(child_empty)),
            None,
            Some(empty_out),
            Some(rec_dir),
            BYTES_PER_GIB,
            None,
        );
        assert_eq!(res_empty, Err("Recording produced no video data"));
    }
}


#[cfg(test)]
mod ui_w09_k3_scope_tests{
    use super::*;
    fn scope(account:u64,app_id:u32,session:u64,output:&str)->RecordingScope{
        RecordingScope{account,app_id,session,output:output.into()}
    }
    fn manager(dir:&Path)->RecordingManager{
        RecordingManager::new_for_test(dir.join("cfg.json"),dir.join("recordings"),BackendCaps::default())
    }
    #[test]
    fn ui_w09_k3_scope_requires_fresh_real_observation_and_does_not_retarget(){
        let dir=tempfile::tempdir().unwrap();let mut mgr=manager(dir.path());
        let a=scope(10,42,3,"DSI-1");let b=scope(10,43,4,"DSI-1");
        assert!(mgr.authorize_scope(&a).is_err());
        mgr.observe_running_scope(Some(scope(0,42,3,"DSI-1")));
        assert!(mgr.running_scope().is_none());
        mgr.observe_running_scope(Some(a.clone()));
        assert!(mgr.authorize_scope(&b).is_err());
        let grant=mgr.authorize_scope(&a).unwrap();
        assert!(grant.valid());
        mgr.observe_running_scope(Some(b.clone()));
        assert!(!grant.valid());
        assert!(mgr.running_scope().as_ref()==Some(&b));
        assert!(mgr.active_scope().is_none());
        assert!(mgr.authorize_scope(&a).is_err());
        mgr.observe_running_scope(None);
        assert!(mgr.running_scope().is_none());
        assert!(!dir.path().join("recordings").exists());
    }
    #[test]
    fn ui_w09_k3_expired_lease_cannot_be_renewed_or_reused(){
        let a=scope(10,42,3,"DSI-1");
        let grant=CaptureGrant::new(a,Instant::now()-std::time::Duration::from_secs(2));
        assert!(!grant.valid());assert!(!grant.renew(Instant::now()));assert!(!grant.valid());
        grant.set_budget(100);assert_eq!(grant.budget(),100);
    }
    #[test]
    fn ui_w09_k3_scoped_receipts_reverse_completion_and_unique_fifo(){
        let dir=tempfile::tempdir().unwrap();let mut mgr=manager(dir.path());
        let a=scope(10,42,3,"DSI-1");let b=scope(11,42,4,"DSI-1");
        let shared=mgr.async_save.clone();let p=dir.path().join("verified-fixture.mp4");
        {let mut s=shared.lock().unwrap();s.in_flight=2;s.scoped_pending.insert(101,a.clone());s.scoped_pending.insert(102,b.clone());}
        record_scoped_save_receipt(&shared,102,Some(42),Some(p.clone()),Some(b.clone()),Err("fixture capacity failure"),None,None);
        record_scoped_save_receipt(&shared,101,Some(42),Some(p.clone()),Some(a.clone()),Ok(Some(p.clone())),Some(1234),None);
        record_scoped_save_receipt(&shared,101,Some(42),Some(p),Some(a.clone()),Err("duplicate"),None,None);
        assert_eq!(mgr.completed_save_receipts(&a).len(),1);
        // The gallery's account-wide reader now uses the global manager.
        // Keep this fixture isolated: verify the actual complete local index,
        // including the account, job and terminal result, without installing
        // a synthetic global recorder or duplicating its gallery projection.
        {
            let status = shared.lock().unwrap();
            let indexed: Vec<_> = status.completed.values().map(|receipt|
                (receipt.job_id, receipt.scope.as_ref().map(|scope| scope.account), receipt.result.is_ok())
            ).collect();
            assert_eq!(indexed, [(101, Some(10), true), (102, Some(11), false)]);
        }
        #[cfg(target_os = "linux")]
        assert!(RecordingManager::try_completed_save_receipts_for_account(0).is_none());
        assert_eq!(mgr.completed_save_receipts(&b).len(),1);
        assert!(mgr.completed_save_receipts(&scope(11,42,3,"DSI-1")).is_empty());
        assert!(mgr.save_receipt(&a,101).unwrap().result.is_ok());
        assert!(mgr.save_receipt(&a,102).is_none());
        assert_eq!(mgr.save_receipt(&b,102).unwrap().result,Err("fixture capacity failure"));
        assert_eq!(mgr.take_completed_save_receipt().unwrap().job_id,102);
        assert_eq!(mgr.take_completed_save_receipt().unwrap().duration_ms,Some(1234));
        assert!(mgr.take_completed_save_receipt().is_none());
        assert!(mgr.save_receipt(&a,101).is_some()); // reading and FIFO delivery independent
    }
    #[test]
    fn ui_w09_k3_tail_range_uses_actual_short_and_full_duration(){
        assert_eq!(tail_range_ms(11234,30),Some((0,11234)));
        assert_eq!(tail_range_ms(49321,30),Some((19321,30000)));
        assert_eq!(tail_range_ms(0,30),None);
        assert!(tail_output_duration_ok(29967,30000));
        assert!(!tail_output_duration_ok(31500,30000));
    }
    #[test]
    fn ui_w36_replay_duration_requires_contiguous_video_not_aac_tail(){
        let row=|pts:&str,duration:&str|format!("packet|pts_time={pts}|duration_time={duration}|flags=K__\n");
        let header="format|start_time=0.000000\n";
        let start=row("0.000000","0.033000");
        let mid=row("0.033000","0.043000");
        let last=row("0.076000","0.033000");
        let short=format!("{start}{last}{mid}{header}"); // decode-order packets
        assert_eq!(replay_output_video_duration_ms(&short,110),Some(109));
        assert_eq!(replay_output_video_duration_ms(&short,300),None); // audio cannot fill the tail
        let gap=format!("{start}{}{header}",row("0.500000","0.033000"));
        assert_eq!(replay_output_video_duration_ms(&gap,533),None);
        assert_eq!(replay_output_video_duration_ms(&format!("{mid}{header}"),70),Some(43));
        assert_eq!(replay_output_video_duration_ms(&format!("{last}{header}"),110),None);
        assert_eq!(replay_output_video_duration_ms(&short.replace("0.033000|flags=K__","N/A|flags=K__"),110),None);
        assert_eq!(replay_output_video_duration_ms(&short.replace("flags=K__","flags=K_C"),110),None);
        assert_eq!(replay_output_video_duration_ms(&format!("{short}{last}"),110),None);
    }

    #[test]
    fn m29x_manual_clip_duration_uses_video_packets_and_rejects_stretched_mp4_metadata() {
        // Normal manual clip exceeding the 30s replay ceiling (45s = 450 * 100ms frames).
        let mut long_video = String::new();
        for i in 0..450u64 {
            let flags = if i == 0 { "K__" } else { "___" };
            long_video.push_str(&format!(
                "packet|pts_time={}|duration_time=0.100000|flags={flags}\n",
                replay_microseconds_text(i * 100_000)
            ));
        }
        long_video.push_str("format|start_time=0.000000\n");
        let long_cov = manual_output_video_coverage(&long_video, 450).unwrap();
        assert_eq!(long_cov.duration_ms, 45_000);
        assert!(manual_mp4_metadata_valid(45_000, 45_000));
        assert!(manual_mp4_metadata_valid(45_000, 44_998));
        assert!(!manual_mp4_metadata_valid(45_000, 45_003));
        assert_eq!(
            verify_manual_video_and_audio(&long_video, 450, Some(45_000), None).map(|v| v.duration_ms),
            Some(45_000)
        );
        // Stretched container/AAC-tail MP4 metadata fails verification.
        assert!(verify_manual_video_and_audio(&long_video, 450, Some(48_500), None).is_none());
        // Dropped decoded frame count or missing terminal duration fails closed.
        assert!(manual_output_video_coverage(&long_video, 449).is_none());
        let missing_last = long_video.replacen(
            "packet|pts_time=44.900000|duration_time=0.100000|flags=___",
            "packet|pts_time=44.900000|duration_time=N/A|flags=___",
            1,
        );
        assert!(manual_output_video_coverage(&missing_last, 450).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m29x_game_switch_stops_orphan_ring_and_clears_residual_sealed_manual() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = manager(dir.path());
        let game_a = scope(10, 42, 3, "DSI-1");
        let game_b = scope(10, 43, 4, "DSI-1");

        // 1. background_armed=false with a still-live ring must stop on game switch.
        mgr.observe_running_scope(Some(game_a.clone()));
        let ring_root = dir.path().join("recordings").join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ring_root).unwrap();
        let session_dir = Arc::new(tempfile::Builder::new().prefix("session-").tempdir_in(&ring_root).unwrap());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let ledger = Arc::new(ReplayLedger::new(session_dir.path().to_owned(), next_ring_segment_prefix(game_a.session)));
        mgr.background_armed = false;
        mgr.ring = Some(RingCapture {
            limits: Arc::new(Mutex::new((15, 1 << 20))),
            stop_flag: Arc::clone(&stop_flag),
            video: mgr.config.video(),
            expected_audio: false,
            started_unix_secs: 1,
            worker: None,
            directory: session_dir,
            children: Arc::new(Mutex::new(vec![Capture::FrozenFixture])),
            ledger,
        });
        mgr.observe_running_scope(Some(game_b.clone()));
        assert!(mgr.ring.is_none());
        assert!(stop_flag.load(Ordering::Acquire));
        assert_eq!(mgr.running_scope().as_ref(), Some(&game_b));

        // Also cover background_armed=false with a live pending_ring on game switch.
        let pending_cancelled = Arc::new(AtomicBool::new(false));
        let pending_finished = Arc::new(AtomicBool::new(true));
        mgr.background_armed = false;
        mgr.pending_ring = Some(PendingRing {
            scope: game_b.clone(),
            deadline: Instant::now() + RING_START_TIMEOUT,
            cancelled: Arc::clone(&pending_cancelled),
            finished: pending_finished,
            result: Arc::new(Mutex::new(None)),
            worker: None,
        });
        mgr.observe_running_scope(Some(game_a.clone()));
        assert!(mgr.pending_ring.is_none());
        assert!(pending_cancelled.load(Ordering::Acquire));

        // 2. covered=None with residual sealed_manual / cover_offer must clear on direct switch to game B.
        let manual_dir = Arc::new(tempfile::tempdir_in(dir.path()).unwrap());
        let manual_weak = Arc::downgrade(&manual_dir);
        mgr.covered = None;
        mgr.sealed_manual = Some(SealedManual {
            scope: game_a.clone(),
            ticket: 88,
            expires: Instant::now() + Duration::from_secs(20),
            staging: manual_dir.path().join("capture.mkv"),
            output: dir.path().join("recordings").join("never.mp4"),
            directory: manual_dir,
            max_bytes: 4096,
            remaining: 4096,
            closed: std::thread::spawn(|| Err("synthetic")),
        });
        let offer_permit = PublicationPermit::new();
        mgr.cover_offer = Some(CoveredReplayOffer {
            scope: game_a.clone(),
            expires: Instant::now() + Duration::from_secs(20),
            configured_mode: RecordingMode::Background,
            ceiling: 4096,
            budget: 4096,
            audio: false,
            permit: offer_permit.clone(),
            source: None,
        });
        mgr.observe_running_scope(Some(game_b.clone()));
        assert!(mgr.sealed_manual.is_none());
        assert!(mgr.sealed_manual_ticket(&game_a).is_none());
        assert!(manual_weak.upgrade().is_none());
        assert!(mgr.cover_offer.is_none());
        assert!(!offer_permit.valid());
    }
    #[test]
    fn w52_manual_terminal_count_must_survive_capture_and_stream_copy() {
        let receipt = ManualCaptureReceipt { audio: true, frames: Some(31) };
        let count = |report| replay_terminal_decoded_frames(report)
            .filter(|&frames| receipt.accepts_decode(frames));
        assert!(receipt.audio);
        assert_eq!(count("frame=31\nprogress=continue\n"), None);
        assert_eq!(count("frame=30\nprogress=end\n"), None);
        assert_eq!(count("frame=32\nprogress=end\n"), None);
        assert_eq!(count("frame=17\nprogress=continue\nframe=31\nprogress=end\n"), Some(31));
        // Losing one picture can leave both durations identical when the
        // audio stream is the longest. A complete MKV remains recoverable.
        assert!(receipt.accepts_remux((1033,31), (1032,31)));
        assert!(!receipt.accepts_remux((1033,31), (1033,30)));
        assert!(!receipt.accepts_remux((1033,31), (1033,32)));
        assert!(!receipt.accepts_remux((1033,30), (1033,30)));
        assert!(!receipt.accepts_remux((1033,31), (782,31)));
        let legacy = ManualCaptureReceipt { audio: false, frames: None };
        assert!(!legacy.accepts_decode(0));
        assert!(legacy.accepts_remux((33,1), (33,1)));
        assert!(!legacy.accepts_remux((66,2), (66,1)));
    }

    #[test]
    fn m26a_short_manual_remux_cannot_collapse_or_stretch_its_tail() {
        let receipt = ManualCaptureReceipt { audio: true, frames: Some(6) };
        let frames = replay_terminal_decoded_frames("frame=3\nprogress=continue\nframe=6\nprogress=end\n").unwrap();
        let source = (200, frames);
        assert!(receipt.accepts_decode(frames)); // original still available as fallback
        for duration in [1, 20, 400] {
            assert!(!receipt.accepts_remux(source, (duration, frames)));
        }
        assert!(receipt.accepts_remux(source, (198, frames)));
        assert!(!receipt.accepts_remux(source, (200, frames - 1)));
        assert!(!receipt.accepts_remux((0, frames), (1, frames)));
        assert!(!receipt.accepts_remux(source, (0, frames)));
        assert!(receipt.accepts_remux((10_000, frames), (9_750, frames)));
        assert!(!receipt.accepts_remux((10_000, frames), (9_749, frames)));
    }

    #[test]
    fn w44_replay_decode_requires_terminal_count_for_all_vfr_samples(){
        let mut pts=0;
        let mut report=String::new();
        for index in 0..800 {
            let duration=[8_000,42_000,25_000,75_000][index%4];
            let flags=if index==0{"K__"}else{"___"};
            report.push_str(&format!("packet|pts_time={}|duration_time={}|flags={flags}\n",
                replay_microseconds_text(pts),replay_microseconds_text(duration)));
            pts+=duration;
        }
        assert_eq!(pts,30_000_000);
        report.push_str("format|start_time=0.000000\n");
        let ended="frame= 200\nprogress=continue\nframe= 800\nprogress=end\n";
        let frames=replay_terminal_decoded_frames(ended).unwrap();
        assert_eq!(replay_output_video_coverage(&report,30_000,frames).unwrap().duration_ms,30_000);
        assert!(replay_output_video_coverage(&report,30_000,799).is_none());
        assert!(replay_output_video_coverage(&report,30_000,801).is_none());
        assert!(replay_terminal_decoded_frames("frame=800\nprogress=continue\n").is_none());
        assert!(replay_terminal_decoded_frames("frame=800\nprogress=continue\nframe=799\nprogress=end\n").is_none());
        assert!(replay_terminal_decoded_frames("frame=799\nframe=800\nprogress=end\n").is_none());
        assert!(replay_terminal_decoded_frames("frame=0\nprogress=end\n").is_none());
    }

    #[test]
    fn w44_replay_does_not_pad_a_stalled_tail_or_present_before_first_key(){
        let origin="format|start_time=0.000000\n";
        let held=format!("packet|pts_time=0.000000|duration_time=30.000000|flags=K__\n{origin}");
        assert!(replay_output_video_coverage(&held,30_000,1).is_none());
        let vfr=format!("packet|pts_time=0.000000|duration_time=0.037000|flags=K__\n\
            packet|pts_time=0.112000|duration_time=0.038000|flags=___\n\
            packet|pts_time=0.037000|duration_time=0.075000|flags=___\n{origin}");
        assert_eq!(replay_output_video_coverage(&vfr,150,3).unwrap().duration_ms,150);
        let padded=vfr.replace("0.038000|flags","0.188000|flags");
        assert!(replay_output_video_coverage(&padded,300,3).is_none());
        let leading=format!("packet|pts_time=0.037000|duration_time=0.075000|flags=K__\n\
            packet|pts_time=0.000000|duration_time=0.037000|flags=___\n\
            packet|pts_time=0.112000|duration_time=0.038000|flags=___\n{origin}");
        assert!(replay_output_video_coverage(&leading,150,3).is_none());
    }

    #[test]
    fn w52_short_replay_needs_visible_aac_inside_the_video_interval() {
        use serde_json::json;
        let video = replay_output_video_coverage(
            "packet|pts_time=1.000000|duration_time=0.010000|flags=K__\nformat|start_time=1.000000\n",
            10, 1).unwrap();
        let covered = |pts: i64, skip: u64, discard: u64| {
            let report = json!({
                "streams":[{"index":1,"codec_name":"aac","sample_rate":"48000",
                            "channels":2,"time_base":"1/48000"}],
                "packets":[{"stream_index":1,"pts":pts,"duration":480,"flags":"K__",
                    "side_data_list":[{"side_data_type":"Skip Samples","skip_samples":skip,
                                       "discard_padding":discard}]}]
            });
            replay_aac_coverage(&report.to_string(),video).is_some()
        };
        // The first key spans [48000,48480) in the audio sample clock.
        assert!(covered(48_000,0,0));
        assert!(covered(47_760,240,0));
        assert!(!covered(47_520,0,0));
        assert!(!covered(48_480,0,0));
        assert!(!covered(47_760,0,240));
        assert!(!covered(48_240,240,0));
        assert!(!covered(i64::MAX,0,0));
    }

    // An exact 48 kHz packet witness, independent of nominal video cadence.
    // No media or codec process; the last packet is the actual partial extent.
    fn replay_audio_fixture(first: i64, end: i64) -> serde_json::Value {
        use serde_json::json;
        assert!(first < end);
        let packets:Vec<_>=(first..end).step_by(1024).map(|pts|
            json!({"stream_index":1,"pts":pts,"duration":(end-pts).min(1024),"flags":"K__"}))
            .collect();
        json!({"streams":[{"index":1,"codec_name":"aac","sample_rate":"48000",
                           "channels":2,"time_base":"1/48000"}],"packets":packets})
    }

    #[test]
    fn w52_replay_audio_follows_exclusive_end_of_real_vfr_last_picture() {
        // Same actual captured window as the video proof. A VFR interval can
        // hold the last admitted picture to the exact excluded source edge.
        // In particular 29.850s is NOT the end of a 30s replay.
        let origin_us=1_000_000i64;
        let mut report=String::new();
        let frames=(0..=29_850_000i64).step_by(50_000).count();
        for relative in (0..=29_850_000i64).step_by(50_000) {
            let pts=origin_us+relative;
            let duration=if relative==29_850_000 {"0.150000"} else {"0.050000"};
            let flags=if relative==0 {"K__"} else {"___"};
            report.push_str(&format!("packet|pts_time={}.{:06}|duration_time={duration}|flags={flags}\n",
                                     pts/1_000_000,pts%1_000_000));
        }
        report.push_str("format|start_time=1.000000\n");
        let video=replay_output_video_coverage(&report,30_000,frames as u64).unwrap();
        assert_eq!((video.first_us,video.last_pts_us,video.end_us,video.duration_ms),
                   (1_000_000,30_850_000,31_000_000,30_000));
        let first=48_000i64;
        let end=31*48_000i64;
        let test=|a,b|replay_aac_coverage(&replay_audio_fixture(a,b).to_string(),video);
        assert_eq!(test(first,end),Some(()));
        // Both of these previously passed despite leaving a final visible
        // picture substantially without audio.
        assert!(test(first,first+29_850*48).is_none());
        assert!(test(first,first+29_800*48).is_none());
        // Preserve exactly the existing bounded 62ms edge allowance, but
        // spend it on actual in-window samples; one sample outside fails.
        assert_eq!(test(first,end-62*48),Some(()));
        assert!(test(first,end-62*48-1).is_none());
        assert_eq!(test(first+30*48,end-32*48),Some(()));
        assert!(test(first+30*48,end-32*48-1).is_none());
        assert!(test(first-30*48,end-80*48).is_none());
        assert!(test(first,end+22*48+1).is_none());
        // A brief missing AAC packet may not be stitched over, stretched or
        // counted as silence; video still has the identical complete window.
        let mut hole=replay_audio_fixture(first,end);
        hole["packets"].as_array_mut().unwrap().remove(701);
        assert!(replay_aac_coverage(&hole.to_string(),video).is_none());
    }

    #[test]
    fn w52_replay_av_cut_uses_first_captured_picture_without_moving_press_end() {
        let source=|pts:&[u64]|ReplaySourceCoverage{pts_ms:pts.into()};
        // Capture window begins inside a 110ms frame gap. Start both streams
        // at the first included picture, not the leading audio-only 60ms.
        // The original end is exclusive regardless of delayed audio/closure.
        let mut pts:Vec<_>=(1_060..=30_960).step_by(50).collect();
        pts.push(30_990);
        let s=source(&pts);
        assert_eq!(replay_export_cut(&s,1_000,31_000,900,true),Some((160,29_940)));
        assert_eq!(replay_export_cut(&s,1_000,31_000,900,false),Some((100,30_000)));
        let short=source(&[1_025,1_050,1_090]);
        assert_eq!(replay_export_cut(&short,1_000,1_100,900,true),Some((125,75)));
        let aligned=source(&[0,20,40,60,80]);
        assert_eq!(replay_export_cut(&aligned,0,100,0,true),Some((0,100)));
        let late=source(&[51,80]);
        assert!(replay_export_cut(&late,0,100,0,true).is_none());
        assert!(replay_export_cut(&source(&[151,200]),0,500,0,true).is_none());
        assert!(replay_export_cut(&source(&[0,500]),0,500,0,true).is_none());
        assert!(replay_export_cut(&source(&[]),0,500,0,true).is_none());
        assert!(replay_export_cut(&s,1_000,31_001,900,true).is_none());
    }

    // Offline packet metadata only. The final exposure can differ from the
    // source by 1-2ms after the native and MP4 timebase rounding steps.
    fn aligned_replay_packet_report(source:&ReplaySourceCoverage,last_hold_ms:u64)->String {
        let pts=&source.pts_ms;
        let mut report=String::new();
        for (i,&ms) in pts.iter().enumerate() {
            let pts_time=replay_microseconds_text((ms-pts[0])*1000);
            let duration_time=replay_microseconds_text(pts.get(i+1).map_or(last_hold_ms,|next|*next-ms)*1000);
            let flags=if i==0 {"K__"} else {"___"};
            report.push_str(&format!("packet|pts_time={pts_time}|duration_time={duration_time}|flags={flags}\n"));
        }
        report+"format|start_time=0.000000\n"
    }

    #[test]
    fn w53_replay_cut_max_lead_uses_export_length_without_relaxing_source_proof() {
        let (begin,end)=(1_000,2_000);
        let source=ReplaySourceCoverage {pts_ms:(1_150..2_000u64).step_by(50).collect::<Vec<_>>().into_boxed_slice()};
        let (offset,length)=replay_export_cut(&source,begin,end,900,true).unwrap();
        let frames=source.pts_ms.len() as u64;
        assert_eq!((offset,length),(250,850));
        for loss in [1,2] {
            let report=aligned_replay_packet_report(&source,50-loss);
            assert!(replay_output_video_timeline(&report,end-begin,frames).is_none());
            let video=replay_verified_video_report(&report,begin..end,length,frames,&source,1).unwrap();
            assert_eq!(video.duration_ms,length-loss);
        }
        // All expected pictures decoded, but the last hold is 10ms too short.
        let short=aligned_replay_packet_report(&source,40);
        assert!(replay_output_video_timeline(&short,length,frames).is_some());
        assert!(replay_verified_video_report(&short,begin..end,length,frames,&source,1).is_none());
        // A missing interior picture still fails even when the decoder and
        // packet count agree and the presentation end remains correct.
        let report=aligned_replay_packet_report(&source,50);
        let missing=report.lines().filter(|line|!line.starts_with("packet|pts_time=0.050000|"))
            .collect::<Vec<_>>().join("\n");
        assert!(replay_output_video_timeline(&missing,length,frames-1).is_some());
        assert!(replay_verified_video_report(&missing,begin..end,length,frames-1,&source,1).is_none());
    }

    #[test]
    fn w53_replay_cut_startup_accepts_149ms_and_keeps_the_original_window() {
        let (begin,end)=(1_000,1_300);
        let source=ReplaySourceCoverage {pts_ms:Box::new([1_150,1_200,1_250])};
        let (offset,length)=replay_export_cut(&source,begin,end,1_000,true).unwrap();
        assert_eq!((offset,length),(150,150));
        let report=aligned_replay_packet_report(&source,49);
        assert!(replay_output_video_timeline(&report,end-begin,3).is_none());
        let verify=|report:&str,window,length| replay_verified_video_report(report,window,length,3,&source,1);
        assert_eq!(verify(&report,begin..end,length).unwrap().duration_ms,149);
        assert!(verify(&aligned_replay_packet_report(&source,20),begin..end,length).is_none());
        // The packet timeline alone would allow both: enforce the frozen
        // span on the declared length and the first source PTS independently.
        assert!(verify(&report,(begin+150)..end,length+1).is_none());
        assert!(verify(&report,(begin+151)..end,length-1).is_none());
        assert!(verify(&report,begin..(end+20),length).is_none());
        assert!(verify(&report,begin..end,0).is_none());
    }

    #[test]
    fn w52_replay_audio_startup_window_requires_substantial_visible_samples() {
        // Short startup, fractional seconds and nearly-full tails all use
        // the clip's absolute shared sample clock, not a zeroed audio track.
        for ms in [10i64,500,1_100,1_900,29_999,30_000] {
            let video=ReplayVideoCoverage{first_us:2_000_000,
                last_pts_us:2_000_000+(ms-1)*1000,end_us:2_000_000+ms*1000,
                duration_ms:ms as u64};
            let first=96_000i64;
            let span=ms*48;
            let end=first+span;
            let check=|a,b|replay_aac_coverage(&replay_audio_fixture(a,b).to_string(),video);
            assert_eq!(check(first,end),Some(()));
            assert!(check(first,first+1).is_none());
            assert!(check(end-1,end).is_none());
            let edge=(62*48).min(span/2);
            assert_eq!(check(first+edge,end),Some(()));
            assert!(check(first+edge+1,end).is_none());
            assert_eq!(check(first,end-edge),Some(()));
            assert!(check(first,end-edge-1).is_none());
            let aac_tail=(22*48).min(span/2);
            assert_eq!(check(first,end+aac_tail),Some(()));
            assert!(check(first,end+aac_tail+1).is_none());
        }
    }

    #[test]
    fn w43_replay_aac_coverage_uses_real_sample_ticks_and_common_video_origin(){
        use serde_json::json;
        let stream=json!({"index":1,"codec_name":"aac","sample_rate":"48000","channels":2,"time_base":"1/48000"});
        let make=|packets:Vec<serde_json::Value>|json!({"streams":[stream.clone()],"packets":packets}).to_string();
        let packet=|pts:i64,duration:i64|json!({"stream_index":1,"pts":pts,"duration":duration,"flags":"K__"});
        let mut initial=packet(-1024,1024);
        initial["flags"]=json!("KD_");
        initial["side_data_list"]=json!([{"side_data_type":"Skip Samples","skip_samples":1024,"discard_padding":0}]);
        // 29.97, 60 and 120 FPS source presentations. AAC is one independent
        // sample clock, with actual video first/last/end rather than frame count.
        for (num,den) in [(30_000i64,1001i64),(60,1),(120,1)]{
            let n=num/den;
            let last=n*den*1_000_000/num;
            let end=(n+1)*den*1_000_000/num;
            let video=ReplayVideoCoverage{first_us:0,last_pts_us:last,end_us:end,duration_ms:(end/1000)as u64};
            let mut good=vec![initial.clone()];
            for i in 0..47 { good.push(packet(i*1024,1024)); }
            assert_eq!(replay_aac_coverage(&make(good.clone()),video),Some(()));
            let mut hole=good.clone(); hole.remove(12);
            assert!(replay_aac_coverage(&make(hole),video).is_none());
            let mut padded_hole=good.clone(); padded_hole.remove(12); padded_hole[11]["duration"]=json!(2048);
            assert!(replay_aac_coverage(&make(padded_hole),video).is_none());
            let mut overlap=good.clone(); overlap[10]["pts"]=json!(8*1024);
            assert!(replay_aac_coverage(&make(overlap),video).is_none());
            assert!(replay_aac_coverage(&make(good[..20].to_vec()),video).is_none()); // early audio tail
            let mut wrong_clock=good.clone();
            for p in &mut wrong_clock {p["pts"]=json!(p["pts"].as_i64().unwrap()+48_000);}
            let shifted=ReplayVideoCoverage{first_us:video.first_us+1_000_000,last_pts_us:video.last_pts_us+1_000_000,
                end_us:video.end_us+1_000_000,..video};
            assert!(replay_aac_coverage(&make(wrong_clock.clone()),shifted).is_some());
            assert!(replay_aac_coverage(&make(wrong_clock),video).is_none());
            let mut extra=good.clone();
            extra.push(packet(47*1024,1024)); extra.push(packet(48*1024,1024)); extra.push(packet(49*1024,1024));
            assert!(replay_aac_coverage(&make(extra),video).is_none());
            let mut corrupt=good.clone(); corrupt[5]["flags"]=json!("K_C");
            assert!(replay_aac_coverage(&make(corrupt),video).is_none());
            let mut unproven_trim=good.clone(); unproven_trim[0]["side_data_list"]=json!([]);
            assert!(replay_aac_coverage(&make(unproven_trim),video).is_none());
            // The final partial duration and actual discard are distinct, not
            // inferred full AAC frames.
            let mut partial=good.clone();
            partial.last_mut().unwrap()["duration"]=json!(900);
            partial.last_mut().unwrap()["side_data_list"]=json!([{"side_data_type":"Skip Samples","skip_samples":0,"discard_padding":100}]);
            assert!(replay_aac_coverage(&make(partial),video).is_some());
        }
    }

    #[test]
    fn ui_w36_only_one_expected_pcm_derived_track_is_accepted(){
        let stereo=r#"{"codec_name":"aac","channels":2,"sample_rate":"48000"}"#;
        assert_eq!(game_audio_layout(r#"{"streams":[]}"#),Some(false));
        assert_eq!(game_audio_layout(&format!(r#"{{"streams":[{stereo}]}}"#)),Some(true));
        assert_eq!(game_audio_layout(&format!(r#"{{"streams":[{stereo},{stereo}]}}"#)),None);
        assert_eq!(game_audio_layout(r#"{"streams":[{"codec_name":"aac","channels":1,"sample_rate":"48000"}]}"#),None);
        assert_eq!(game_audio_layout(r#"{"streams":[{"codec_name":"pcm_s16le","channels":2,"sample_rate":"48000"}]}"#),None);
    }
    #[test]
    fn ui_w09_k3_bare_capture_never_creates_files_or_guesses_game(){
        let dir=tempfile::tempdir().unwrap();let mut mgr=manager(dir.path());
        let a=scope(10,42,3,"DSI-1");
        mgr.config.mode=RecordingMode::Background;mgr.observe_running_scope(Some(a));
        assert!(mgr.start_background_capture().is_err());
        assert!(mgr.save_recent_clip(30,Some(42)).is_err());
        assert!(mgr.start_manual(Some(42),1).is_err());
        assert!(!dir.path().join("recordings").exists());
    }
}


#[cfg(test)]
mod ui_w10_rolling_replay_tests{
    use super::*;
    const PREFIX:&str="ring_777_";
    fn scope(account:u64,app_id:u32,session:u64,output:&str)->RecordingScope{
        RecordingScope{account,app_id,session,output:output.into()}
    }
    #[cfg(target_os="linux")]
    fn manager(root:&Path)->RecordingManager{
        RecordingManager::new_for_test(root.join("cfg.json"),root.join("recordings"),BackendCaps::default())
    }
    fn ledger(dir:&Path)->Arc<ReplayLedger>{Arc::new(ReplayLedger::new(dir.to_owned(),PREFIX.into()))}
    fn frame_range(l:&ReplayLedger,base:Instant,wall:SystemTime,first:u64,last:u64){
        for i in first..=last{let d=Duration::from_millis(i*100);l.note_frame(base+d,wall+d).unwrap();}
    }
    fn closed_row(l: &ReplayLedger, seq: u64, start: u64, end: u64) -> String {
        let name = format!("{}{seq:06}.ts", l.prefix);
        // Strictly synthetic non-media bytes exercise close provenance only.
        fs::write(l.root.join(&name), format!("fixture-{seq}")).unwrap();
        format!("{name},{:.3},{:.3}", start as f64 / 1000.0, end as f64 / 1000.0)
    }
    fn closed(l:&ReplayLedger,seq:u64,start:u64,end:u64){
        l.append_closed(&closed_row(l, seq, start, end)).unwrap();
    }
    fn source_range(l: &ReplayLedger, at: Instant, first: u64, last: u64) {
        for i in first..=last {
            l.note_source_frame(at + Duration::from_millis(i * 100), 1_000_000 + i * 100_000_000)
                .unwrap();
        }
    }

    // Only synthetic timestamps and temporary files; no compositor, account,
    // audio stream, real recording or network access is involved.
    #[test]
    fn w50_cover_offer_pins_the_closed_tail_at_the_edge_not_the_open_segment() {
        let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());let now=Instant::now();
        for i in 0..=336 {l.note_source_frame(now,1_000_000+i*100_000_000).unwrap();
            if i>0 && i%20==0 {closed(&l,i/20-1,(i-20)*100,i*100);}}
        let cutoff=Instant::now();let expires=cutoff+Duration::from_secs(20);
        let mut s=l.state.lock().unwrap();
        assert!(l.pin_covered_tail(&mut s,cutoff,expires).is_none(),"poll alone is never a fence");
        s.source_stopped=true;
        let mut r=l.pin_covered_tail(&mut s,cutoff,expires).unwrap();
        assert_eq!((r.begin,r.end),(2000,32_000));assert_eq!(s.readers,1);drop(s);
        assert_eq!(r.wait_closed().unwrap().last().unwrap().seq,15);
        assert!(r.restrict_cover_tail(0).is_err());
        r.restrict_cover_tail(1).unwrap();assert_eq!((r.begin,r.end),(31_000,32_000));
        assert_eq!(r.coverage.as_ref().unwrap().pts_ms.len(),10);
        l.note_source_frame(Instant::now(),99_000_000_000).unwrap();
        let late=closed_row(&l,16,32_000,34_000);
        assert_eq!(l.append_closed_until(&late,Instant::now()),Err(REPLAY_SOURCE_STOPPED));
        assert_eq!(r.wait_closed().unwrap().len(),1);
        assert_eq!(r.ticket.as_ref().unwrap().deadline.get(),Some(&expires));
        drop(r);assert_eq!(l.state.lock().unwrap().readers,0);
    }

    #[test]
    fn w50_cover_offer_rejects_empty_late_unproved_or_spent_fragments() {
        for case in ["empty","late","stale-clock","stalled-closes","spent","error","expiry","already-ended"] {
            let d=tempfile::tempdir().unwrap();let l=ledger(d.path());let now=Instant::now();
            source_range(&l,now,0,35);
            if case!="empty"{closed(&l,0,0,2000);}
            if case=="stalled-closes"{source_range(&l,now,36,100);}
            let cutoff=Instant::now();let mut expires=cutoff+Duration::from_secs(20);
            let mut state=l.state.lock().unwrap();state.source_stopped=true;
            match case {
                "late"=>state.closed.back_mut().unwrap().closed_at=cutoff+Duration::from_millis(1),
                "stale-clock"=>state.source_pts=None,
                "spent"=>{state.saved_replay_segments.insert(0);},
                "error"=>state.error=Some("synthetic failure"),
                "expiry"=>expires=cutoff,
                "already-ended"=>state.ended=true,
                _=>{},
            }
            assert!(l.pin_covered_tail(&mut state,cutoff,expires).is_none(),"{case}");
            assert_eq!(state.readers,0);
        }
    }

    #[cfg(target_os="linux")]
    fn w50_cover_setup(root:&Path,bytes:Option<&[u8]>)->(RecordingManager,RecordingScope,Arc<ReplayLedger>,CaptureGrant) {
        let owner=scope(7,42,3,"synthetic");let mut m=manager(root);
        m.config.mode=RecordingMode::Background;
        let out=root.join("recordings");let ringroot=out.join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ringroot).unwrap();
        let dir=Arc::new(tempfile::Builder::new().prefix("session-").tempdir_in(ringroot).unwrap());
        let l=ledger(dir.path());let now=Instant::now();
        for i in 0..=25 {l.note_source_frame(now,1_000_000+i*100_000_000).unwrap();}
        if let Some(data)=bytes {
            let name=format!("{PREFIX}000000.ts");fs::write(dir.path().join(&name),data).unwrap();
            l.append_closed(&format!("{name},0.000,2.000")).unwrap();
        }
        m.observe_running_scope(Some(owner.clone()));
        let grant=m.authorize_scope(&owner).unwrap();grant.bind_replay_source(&l).unwrap();
        m.ring=Some(RingCapture{limits:Arc::new(Mutex::new((20,1<<20))),
            stop_flag:Arc::new(AtomicBool::new(false)),video:m.config.video(),expected_audio:false,
            started_unix_secs:1,worker:None,directory:dir,children:Arc::new(Mutex::new(vec![Capture::FrozenFixture])),
            ledger:l.clone()});m.background_armed=true;
        (m,owner,l,grant)
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w50_cover_offer_requires_original_edge_one_owner_and_live_window() {
        for boundary in ["private","focus","account","launch","output","app","mode","cancel","expiry","return","legacy","empty","inflight"] {
            let root=tempfile::tempdir().unwrap();
            let (mut m,owner,l,grant)=w50_cover_setup(root.path(),(boundary!="empty").then_some(b"fixture".as_slice()));
            if boundary=="inflight" {
                let mut jobs=m.async_save.lock().unwrap();jobs.in_flight=1;jobs.scoped_pending.insert(7,owner.clone());
                jobs.save_permits.insert(7,PublicationPermit::new());
            }
            if boundary=="legacy"{m.fence_replay_for_cover(&owner);}else{m.fence_replay_offer_for_cover(&owner);}
            assert!(!grant.valid());assert!(m.ring.is_none());assert!(!m.background_armed);
            assert!(grant.submit_if_current::<()>(||panic!("new capture after cover")).is_err());
            if matches!(boundary,"legacy"|"empty"|"inflight") {
                assert_eq!(m.covered_replay_offer_ms(&owner),None,"{boundary}");
                assert!(m.save_covered_replay_scoped(&owner,30).is_err());
                continue;
            }
            assert_eq!(m.covered_replay_offer_ms(&owner),Some(2000));
            let original_deadline=m.cover_offer.as_ref().unwrap().expires;
            m.fence_replay_offer_for_cover(&owner);m.observe_covered_scope(&owner);
            assert_eq!(m.cover_offer.as_ref().unwrap().expires,original_deadline);
            let mut foreign=owner.clone();
            match boundary {
                "private"=>m.clear_sealed_replay(), "focus"=>m.observe_running_scope(None),
                "return"=>m.observe_running_scope(Some(owner.clone())),
                "mode"=>{let mut cfg=m.config.clone();cfg.mode=RecordingMode::Manual;m.update_config(cfg).unwrap();},
                "cancel"=>m.stop_background_capture(),
                "expiry"=>{m.covered.as_mut().unwrap().expires=Instant::now();m.observe_covered_scope(&owner);},
                _=>{match boundary {"account"=>foreign.account+=1,"launch"=>foreign.session+=1,
                    "output"=>foreign.output.push_str("2"),_=>foreign.app_id+=1,}
                    assert_eq!(m.covered_replay_offer_ms(&foreign),None);
                    assert!(m.save_covered_replay_scoped(&foreign,30).is_err());m.observe_covered_scope(&foreign);}
            }
            assert_eq!(m.covered_replay_offer_ms(&owner),None,"{boundary}");
            assert!(m.save_covered_replay_scoped(&owner,30).is_err(),"{boundary}");
            assert_eq!(l.state.lock().unwrap().readers,0);
            assert!(m.async_save.lock().unwrap().scoped_pending.is_empty());
        }
    }

    #[cfg(target_os="linux")]
    #[test]
    fn m27u_fault_and_same_visible_scope_return_retire_live_duration_without_erasing_close() {
        let tmp=tempfile::tempdir().unwrap();
        // Only synthetic metadata / frozen child. No media bytes or encoder.
        let (mut m,owner,old,grant)=w50_cover_setup(tmp.path(),None);
        {
            let mut state=old.state.lock().unwrap();
            state.closed.push_back(memory_segment(0,0,2000,Instant::now()));
            state.next_seq=1; state.last_end=Some(2000);
            assert_eq!(current_recently_closed_replay_ms(&state),2000);
        }
        assert_eq!(m.scope_capability_readback(&owner).unwrap().sealed_replay_ms,Some(2000));
        let pending=old.admit_at(30,Instant::now()).unwrap();
        assert!(m.active_scope().is_some());
        old.fail("Replay capture ended unsuccessfully");
        {
            let state=old.state.lock().unwrap();
            assert_eq!(current_closed_replay_ms(&state),2000);
            assert_eq!(state.closed.len(),1);
            assert_eq!(current_recently_closed_replay_ms(&state),0);
        }
        assert!(!m.is_recording());
        assert!(m.active_scope().is_none());
        let readback=m.scope_capability_readback(&owner).unwrap();
        assert_eq!(readback.sealed_replay_ms,Some(0));
        assert!(matches!(readback.phase,RecordingReadbackPhase::Failed{..}));
        assert!(pending.wait_closed().is_err());
        assert!(old.admit_at(30,Instant::now()).is_err());
        // The M27E observer publishes a None edge for replacement even when
        // the new scope's connector name/game/session compare equal.
        m.observe_running_scope(None);
        assert!(!grant.valid());
        assert!(m.scope_capability_readback(&owner).is_none());
        m.observe_running_scope(Some(owner.clone()));
        let next=m.scope_capability_readback(&owner).unwrap();
        assert_eq!(next.sealed_replay_ms,Some(0));
        assert_eq!(next.phase,RecordingReadbackPhase::Idle);
        assert!(m.active_scope().is_none());
        assert_eq!(old.state.lock().unwrap().closed.len(),1);
        assert!(old.note_source_frame(Instant::now(),3_000_000_000).is_err());
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w50_cover_offer_keeps_preexisting_eligible_job_without_minting_a_second_one() {
        let tmp=tempfile::tempdir().unwrap();let (mut m,owner,l,_)=w50_cover_setup(tmp.path(),Some(b"part"));
        for i in 26..=300 {l.note_source_frame(Instant::now(),1_000_000+i*100_000_000).unwrap();
            if i%20==0 {closed(&l,i/20-1,(i-20)*100,i*100);}}
        let read=l.admit(DEFAULT_CLIP_DURATION_SECS).unwrap();assert_eq!(read.wait_closed().unwrap().len(),15);
        let permit=PublicationPermit::new();
        {
            let mut jobs=m.async_save.lock().unwrap();jobs.in_flight=1;
            jobs.scoped_pending.insert(123,owner.clone());jobs.save_permits.insert(123,permit.clone());
            jobs.replay_reads.insert(123,read.ticket.as_ref().unwrap().clone());
        }
        m.fence_replay_offer_for_cover(&owner);
        assert_eq!(m.covered_replay_scope(),Some(&owner));assert!(permit.valid());
        assert_eq!(m.covered_replay_offer_ms(&owner),None);
        assert!(m.save_covered_replay_scoped(&owner,30).is_err());
        assert_eq!(m.async_save.lock().unwrap().in_flight,1);
        m.clear_sealed_replay();assert!(!permit.valid());
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w52_ring_retirement_does_not_relock_a_committed_cover_fence() {
        let root = tempfile::tempdir().unwrap();
        let (mut manager, owner, ledger, grant) = w50_cover_setup(root.path(), Some(b"fixture"));
        let ring = manager.ring.take().unwrap();
        let (_, state) = grant.fence_background_cover(&owner, &ledger, Instant::now).unwrap();
        assert!(state.source_stopped);
        // Hold the actual cover ledger guard until Drop has finished. An
        // unconditional second stop cannot finish here; it is not a new fence.
        let (started, ready) = std::sync::mpsc::channel();
        let (finished, done) = std::sync::mpsc::channel();
        let cleanup = std::thread::spawn(move || {
            started.send(()).unwrap();
            drop(ring);
            let _ = finished.send(());
        });
        ready.recv().unwrap();
        let retired = done.recv_timeout(Duration::from_secs(5));
        drop(state);
        cleanup.join().unwrap();
        assert!(retired.is_ok(), "retiring a fenced ring waited for its sealed ledger");
        assert!(!grant.valid());
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w50_cover_offer_single_explicit_press_uses_one_actual_job_receipt() {
        let ffmpeg=find_executable_in_path("ffmpeg").expect("B4 needs ffmpeg");
        assert!(find_executable_in_path("ffprobe").is_some(),"B4 needs ffprobe");
        let root=tempfile::tempdir().unwrap();let fixture=root.path().join("public-synthetic.ts");
        assert!(media_command(&ffmpeg).args(["-nostdin","-v","error","-f","lavfi","-i",
            "color=c=blue:s=32x32:r=10:d=2","-an","-c:v","mpeg2video","-bf","0","-g","10",
            "-muxdelay","0","-muxpreload","0","-f","mpegts"]).arg(&fixture).status().unwrap().success());
        for good in [true,false] {
            let sub=root.path().join(if good{"closed"}else{"invalid"});
            let data=if good{fs::read(&fixture).unwrap()}else{b"not a media segment".to_vec()};
            let (mut m,owner,_,_)=w50_cover_setup(&sub,Some(&data));
            m.backend_override.as_mut().unwrap().recorder=Some(RecorderBackend::NativeGameCaptureFfmpeg{
                ffmpeg:ffmpeg.clone(),encoder:VideoEncoder::Mpeg4});
            m.fence_replay_offer_for_cover(&owner);m.observe_covered_scope(&owner);
            assert_eq!(m.covered_replay_offer_ms(&owner),Some(2000));
            assert!(m.save_covered_replay_scoped(&owner,0).is_err());
            let admission=m.save_covered_replay_scoped(&owner,30).unwrap();
            assert_eq!(admission.scope,owner);assert_ne!(admission.job_id,0);
            assert_eq!(m.covered_replay_offer_ms(&owner),None);
            assert!(m.save_covered_replay_scoped(&owner,30).is_err());
            m.wait_for_save_for_test(Duration::from_secs(22));
            let receipt=m.save_receipt(&owner,admission.job_id).expect("the original job must finish");
            assert_eq!(receipt.scope.as_ref(),Some(&owner));assert_eq!(receipt.result.is_ok(),good,"{receipt:?}");
            if good {
                let asset=m.published_asset(owner.account,admission.job_id).expect("verified owner asset");
                assert_eq!(receipt.result.unwrap(),asset.path);assert_eq!(Some(asset.path),receipt.expected_path);
            } else {assert!(m.published_asset(owner.account,admission.job_id).is_none());}
        }
    }

    #[test]
    fn ui_w22_replay_aac_first_video_preroll_uses_selected_real_key_pts() {
        let fixture=serde_json::json!({
            "packets":[{"stream_index":0,"pts":0,"pts_time":"0.000000","dts_time":"-0.001000","flags":"K__"}],
            "streams":[{"index":0,"time_base":"1/90000"}],
            "format":{"start_time":"-0.021000"}
        });
        let measured=|v:&serde_json::Value|replay_first_video_preroll_us(&v.to_string());
        assert_eq!(measured(&fixture),Some(21_000)); // real #2 synthetic metadata, not DTS
        let mut zero=fixture.clone();
        zero["format"]["start_time"]=serde_json::json!("0.000000");
        assert_eq!(measured(&zero),Some(0));
        assert_eq!(replay_timestamp_us("-0.021000"),Some(-21_000));
        assert_eq!(replay_timestamp_us("1.002003"),Some(1_002_003));
        assert_eq!(replay_timestamp_us("0.000001"),Some(1));
        for invalid in ["N/A","NaN","1e-3","0.0000001","-","1.","9223372036854775808.0"] {
            assert_eq!(replay_timestamp_us(invalid),None, "{invalid}");
        }
        for flags in ["___","K_C","KD_"] {
            let mut bad=fixture.clone();
            bad["packets"][0]["flags"]=serde_json::json!(flags);
            assert_eq!(measured(&bad),None);
        }
        let mut bad=fixture.clone();
        bad["packets"][0]["stream_index"]=serde_json::json!(1);
        assert_eq!(measured(&bad),None);
        let mut bad=fixture.clone();
        bad["packets"][0]["pts"]=serde_json::json!(90); // clock disagrees by 1ms
        assert_eq!(measured(&bad),None);
        let mut bad=fixture.clone();
        bad["streams"][0]["time_base"]=serde_json::json!("1/0");
        assert_eq!(measured(&bad),None);
        let mut bad=fixture.clone();
        bad["packets"]=serde_json::json!([]);
        assert_eq!(measured(&bad),None);
        let mut bad=fixture.clone();
        bad["packets"]=serde_json::json!([fixture["packets"][0].clone(),fixture["packets"][0].clone()]);
        assert_eq!(measured(&bad),None);
        for invalid in ["N/A","0.001000","-0.022001"] {
            let mut bad=fixture.clone();
            bad["format"]["start_time"]=serde_json::json!(invalid);
            assert_eq!(measured(&bad),None);
        }
    }

    #[test]
    fn w39_replay_silent_fragments_require_a_clean_zero_origin_keyframe() {
        let mut first=serde_json::json!({
            "packets":[{"stream_index":0,"pts":90,"pts_time":"0.001000","flags":"K__"}],
            "streams":[{"index":0,"time_base":"1/90000"}],
            "format":{"start_time":"0.001000"}
        });
        assert_eq!(replay_segment_alignment_us(&first.to_string(),false),Some(0));
        first["format"]["start_time"]=serde_json::json!("-0.020000");
        assert_eq!(replay_segment_alignment_us(&first.to_string(),true),Some(21_000));
        assert_eq!(replay_segment_alignment_us(&first.to_string(),false),None);
        first["format"]["start_time"]=serde_json::json!("0.001000");
        for flags in ["___","KD_","K_C"] {
            first["packets"][0]["flags"]=serde_json::json!(flags);
            assert_eq!(replay_segment_alignment_us(&first.to_string(),false),None);
            assert_eq!(replay_segment_alignment_us(&first.to_string(),true),None);
        }

        let non_key="packet|pts_time=0.000000|duration_time=0.033000|flags=___";
        let key="packet|pts_time=0.033000|duration_time=0.033000|flags=K__";
        let origin="format|start_time=0.000000";
        assert_eq!(replay_output_video_duration_ms(&format!("{non_key}\n{key}\n{origin}"),66),None);
        let first_key=non_key.replace("flags=___","flags=K__");
        let next_delta=key.replace("flags=K__","flags=___");
        assert_eq!(replay_output_video_duration_ms(&format!("{first_key}\n{next_delta}\n{origin}"),66),Some(66));
    }

    fn w53_prune_fixture(root: &Path) -> Arc<ReplayLedger> {
        let l = ledger(root);
        let now = Instant::now();
        for i in 0..=320 {
            l.note_source_frame(now, 1_000_000 + i * 100_000_000).unwrap();
            if i != 0 && i % 20 == 0 {
                closed(&l, i / 20 - 1, (i - 20) * 100, i * 100);
            }
        }
        l
    }

    #[test]
    fn w53_slow_ring_prune_does_not_block_source_or_cover_tail() {
        use std::sync::mpsc;
        // Block each operation independently, without deleting or recording
        // anything. The UI path must finish while the disk gate is still shut.
        for pause_unlink in [false, true] {
            let dir = Arc::new(tempfile::tempdir().unwrap());
            let l = w53_prune_fixture(dir.path());
            #[cfg(target_os = "linux")]
            let ring = RingCapture {
                directory: Arc::clone(&dir), ledger: Arc::clone(&l), worker: None,
                limits: Arc::new(Mutex::new((16, 1024))), started_unix_secs: 1,
                stop_flag: Arc::new(AtomicBool::new(false)), expected_audio: false,
                children: Arc::new(Mutex::new(vec![Capture::FrozenFixture])),
                video: RecordingConfig::default().video(),
            };
            let oldest = l.root.join(format!("{PREFIX}000000.ts"));
            let other_dir = tempfile::tempdir().unwrap();
            let replacement = ledger(other_dir.path());
            let other_file = replacement.root.join(format!("{PREFIX}000000.ts"));
            fs::write(&other_file, b"other session").unwrap();
            let (entered, reached) = mpsc::channel();
            let (release, gate) = mpsc::channel();
            let work = Arc::clone(&l);
            let worker = std::thread::spawn(move || {
                let pause = || {
                    entered.send(()).unwrap();
                    gate.recv_timeout(Duration::from_secs(5)).unwrap();
                };
                work.prune_closed_with(128, 16, 1024, || false, |path| {
                    if !pause_unlink { pause(); }
                    read_closed_segment_stamp(path)
                }, |path| {
                    assert!(pause_unlink, "stop during stat must cancel before unlink");
                    assert_eq!(path, oldest.as_path());
                    pause();
                    Ok(())
                })
            });
            reached.recv_timeout(Duration::from_secs(5)).unwrap();
            let free = l.state.try_lock().is_ok();
            if !free {
                let _ = release.send(());
                let _ = worker.join();
                panic!("ring filesystem I/O held the live source ledger");
            }
            let now = Instant::now();
            l.note_source_frame(now, 1_000_000 + 321 * 100_000_000u64).unwrap();
            #[cfg(target_os = "linux")]
            assert!(matches!(ring.capture_readback(capture_exited_reason),
                Some((RecordingReadbackPhase::Healthy { .. }, 30_000))));
            let owner = scope(3, 4, 5, "synthetic");
            #[cfg(target_os = "linux")]
            let (cut, mut state) = {
                let grant = CaptureGrant::new(owner.clone(), now);
                grant.bind_replay_source(&l).unwrap();
                assert!(grant.fence_background_cover(&scope(3, 7, 6, "synthetic"), &l, || now).is_none());
                grant.fence_background_cover(&owner, &l, || now).unwrap()
            };
            #[cfg(not(target_os = "linux"))]
            let (cut, mut state) = {
                let _ = owner;
                let mut state = l.state.lock().unwrap();
                l.commit_source_stop(&mut state);
                (now, state)
            };
            let pinned = l.pin_covered_tail(&mut state, cut, cut + Duration::from_secs(20)).unwrap();
            assert_eq!((pinned.begin, pinned.end), (2_000, 32_000));
            drop(state);
            release.send(()).unwrap();
            assert_eq!(worker.join().unwrap().unwrap(), if pause_unlink { 1 } else { 0 });
            assert!(pinned.wait_closed().unwrap().iter().map(|s| s.seq).eq(1..16));
            assert_eq!(fs::read(&other_file).unwrap().as_slice(), b"other session");
            let state = l.state.lock().unwrap();
            assert!(state.pruning.is_none());
            assert_eq!(state.closed.front().unwrap().seq, if pause_unlink { 1 } else { 0 });
        }
    }

    #[test]
    fn w53_ring_prune_preserves_pins_and_refuses_changed_closed_file() {
        let dir = tempfile::tempdir().unwrap();
        let l = w53_prune_fixture(dir.path());
        let now = Instant::now();
        l.note_source_frame(now, 1_000_000 + 321 * 100_000_000u64).unwrap();
        let pin = l.admit_at(30, now).unwrap();
        for (used, over) in [(128, false), (1025, true)] {
            let result = l.prune_closed_with(used, 16, 1024, || false,
                |_| panic!("stat while pinned"), |_| panic!("unlink while pinned"));
            assert_eq!(result.is_err(), over);
        }
        assert_eq!(l.state.lock().unwrap().closed.len(), 16);
        drop(pin);
        let oldest = l.root.join(format!("{PREFIX}000000.ts"));
        fs::write(&oldest, b"different synthetic file length").unwrap();
        assert!(l.prune_closed_with(128, 16, 1024, || false, read_closed_segment_stamp,
            |_| panic!("unlink with a mismatched receipt")).is_err());
        assert_eq!(fs::read(&oldest).unwrap().as_slice(), b"different synthetic file length");
        let state = l.state.lock().unwrap();
        assert!(state.error.is_some() && state.ended && state.pruning.is_none());
        drop(state);

        // Real volume errors during off-lock stat must propagate instead of
        // collapsing to a generic integrity failure.
        let missing_dir = tempfile::tempdir().unwrap();
        let missing_ledger = w53_prune_fixture(missing_dir.path());
        let missing_oldest = missing_ledger.root.join(format!("{PREFIX}000000.ts"));
        fs::remove_file(&missing_oldest).unwrap();
        let err = missing_ledger.prune_closed_with(128, 16, 1024, || false,
            read_closed_segment_stamp, |_| panic!("unlink on missing segment")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let missing_state = missing_ledger.state.lock().unwrap();
        assert_eq!(missing_state.error, Some(RECORDING_VOLUME_MISSING));
        assert!(missing_state.ended && missing_state.pruning.is_none());
    }

    #[test]
    fn w39_replay_admission_pins_only_the_retained_tail_without_moving_the_cutoff() {
        let l=ledger(Path::new("memory-only"));
        let now=Instant::now();
        for i in 0..=400 {
            l.note_source_frame(now,1_000_000+i*100_000_000).unwrap();
        }
        {
            let mut s=l.state.lock().unwrap();
            s.next_seq=20;
            s.last_end=Some(40_000);
            for seq in 16..20 {
                s.closed.push_back(ClosedReplaySegment {
                    seq,start_ms:seq*2000,end_ms:(seq+1)*2000,path:PathBuf::from("fixture.ts"),
                    stamp:TrimSourceStamp { len:1,modified:SystemTime::UNIX_EPOCH,#[cfg(unix)] unix:(0,0,0,0) },
                    closed_at:now,
                });
            }
            assert_eq!(current_closed_replay_ms(&s),8_000);
        }
        let tail=l.admit_at(30,now).unwrap();
        assert_eq!((tail.begin,tail.end),(32_000,40_000));
        assert!(tail.coverage.as_ref().unwrap().pts_ms.iter().copied().eq((32_000..40_000).step_by(100)));
        let shorter=l.admit_at(3,now).unwrap();
        assert_eq!((shorter.begin,shorter.end),(37_000,40_000));
        assert!(shorter.coverage.as_ref().unwrap().pts_ms.iter().copied().eq((37_000..40_000).step_by(100)));
        for i in 401..=410 {
            l.note_source_frame(now,1_000_000+i*100_000_000).unwrap();
        }
        assert_eq!(l.state.lock().unwrap().latest_ms,41_000);
        assert_eq!(tail.wait_closed().unwrap().iter().map(|s|s.seq).collect::<Vec<_>>(),[16,17,18,19]);
        assert_eq!(tail.end,40_000); // later input never moves this admitted cutoff
        assert!(tail.coverage.as_ref().unwrap().pts_ms.iter().copied().eq((32_000..40_000).step_by(100)));
        drop(tail);
        drop(shorter);
        l.state.lock().unwrap().closed.clear(); // simulate complete quota eviction, no filesystem
        assert_eq!(l.admit_at(30,now).err(),Some("Replay has not closed a segment"));

        let next=ledger(Path::new("different-memory-only"));
        next.note_source_frame(now,1_000_000).unwrap();
        next.note_source_frame(now,101_000_000).unwrap();
        let cold=next.admit_at(30,now).unwrap();
        assert_eq!((cold.begin,cold.end),(0,100)); // wait for this generation's first close only
        assert!(next.state.lock().unwrap().closed.is_empty());
    }

    #[test]
    fn ui_w22_replay_aac_concat_differences_preserve_half_open_video_interval() {
        // The checked #2 zero-offset AAC fixture has 15 true 2s intervals.
        // First format origin is -21ms; later first video start is zero.
        let mut d=[0i64;15];d[0]=21_000;
        let adjusted:Vec<u64>=(0..d.len()).map(|i|
            replay_concat_duration_us(2_000,d[i],d.get(i+1).copied().unwrap_or(0)).unwrap()
        ).collect();
        assert_eq!(adjusted[0],2_021_000);
        assert!(adjusted[1..].iter().all(|&us|us==2_000_000));
        assert_eq!(adjusted.iter().sum::<u64>()-replay_shifted_us(0,d[0]).unwrap(),30_000_000);
        assert_eq!(replay_microseconds_text(adjusted[0]),"2.021000");
        assert_eq!(replay_microseconds_text(replay_shifted_us(0,d[0]).unwrap()),"0.021000");
        // Silent/subsequent segments and a positive original seek retain
        // their exact video length; a later preroll cancels across joins.
        assert_eq!(replay_concat_duration_us(2_000,0,0),Some(2_000_000));
        assert_eq!(replay_shifted_us(37,0),Some(37_000));
        assert_eq!(replay_shifted_us(37,21_000),Some(58_000));
        assert_eq!(replay_concat_duration_us(2_000,0,21_000),Some(1_979_000));
        assert_eq!(replay_concat_duration_us(2_000,21_000,0),Some(2_021_000));
        assert_eq!(replay_concat_duration_us(1,0,21_000),None);
        assert_eq!(replay_concat_duration_us(0,0,0),None);
        assert_eq!(replay_concat_duration_us(2_000,22_001,0),None);
        assert_eq!(replay_concat_duration_us(2_000,-1,0),None);
        assert_eq!(replay_concat_duration_us(u64::MAX,0,0),None);
        assert_eq!(replay_shifted_us(u64::MAX,0),None);
        assert_eq!(replay_shifted_us(0,-1),None);
    }

    #[test]
    fn ui_w22_replay_iris_987_frame_exclusive_tail_uses_only_proved_segments() {
        let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());let at=Instant::now();
        let note=|index:u64| {
            let ms=index*1000/30;
            l.note_source_frame(at+Duration::from_millis(ms),1_000_000+ms*1_000_000).unwrap();
        };
        for index in 0..987 {note(index);}
        for seq in 0..16 {closed(&l,seq,seq*2000,(seq+1)*2000-1);}
        {
            let state=l.state.lock().unwrap();
            assert_eq!((state.next_seq,state.last_end,state.latest_ms),(16,Some(31999),32866));
            assert_eq!(state.closed[15].end_ms,31999);
            assert!(!state.accepted_source_ms.contains(&31999));
            assert!(state.accepted_source_ms.contains(&32000));
            assert_eq!(proved_closed_replay_end(&state),Some(32000));
            assert_eq!(current_closed_replay_ms(&state),30_000);
        }
        let pin=l.seal_closed_prefix().unwrap();
        assert_eq!((pin.begin,pin.end),(2000,32000));
        let selected=pin.wait_closed().unwrap();
        assert_eq!(selected.iter().map(|seg|seg.seq).collect::<Vec<_>>(),(1..16).collect::<Vec<_>>());
        assert_eq!(pin.begin.checked_sub(selected[0].start_ms),Some(0));
        assert_eq!(selected.last().unwrap().end_ms,32000);
        {
            let state=l.state.lock().unwrap();
            let frames:Vec<_>=state.accepted_source_ms.iter().copied()
                .filter(|&ms|ms>=pin.begin&&ms<pin.end).collect();
            assert_eq!((frames.len(),frames[0],*frames.last().unwrap()),(900,2000,31966));
            assert_eq!(state.closed[15].end_ms,31999); // original receipt unchanged
        }
        // Later input and a later close may advance the live replay, never
        // an existing frozen lease or a shorter tail derived from it.
        for index in 987..1040 {note(index);}
        closed(&l,16,32000,33999);
        assert_eq!(l.state.lock().unwrap().last_end,Some(33999));
        l.stop_source();
        assert!(l.seal_closed_prefix().is_err());
        let seven=pin.shorter_sealed_tail(7).unwrap();
        assert_eq!((seven.begin,seven.end),(25000,32000));
        assert_eq!(seven.wait_closed().unwrap().iter().map(|seg|seg.seq).collect::<Vec<_>>(),[12,13,14,15]);
        assert_eq!(pin.wait_closed().unwrap().iter().map(|seg|seg.seq).collect::<Vec<_>>(),(1..16).collect::<Vec<_>>());
    }

    #[test]
    fn ui_w22_replay_iris_one_ms_proof_rejects_missing_exact_sample_or_raw_sample() {
        for (raw_seen,next) in [(false,2001u64),(true,2000u64)] {
            let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());let at=Instant::now();
            source_range(&l,at,0,19);
            if raw_seen {l.note_source_frame(at+Duration::from_millis(1999),2_000_000_000).unwrap();}
            l.note_source_frame(at+Duration::from_millis(next),1_000_000+next*1_000_000).unwrap();
            closed(&l,0,0,1999);
            let state=l.state.lock().unwrap();
            assert_eq!(proved_closed_replay_end(&state),Some(1999));
            assert_eq!(current_closed_replay_ms(&state),1999);
        }
        let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());
        frame_range(&l,Instant::now(),SystemTime::now(),0,20);closed(&l,0,0,1999);
        assert_eq!(proved_closed_replay_end(&l.state.lock().unwrap()),Some(1999));
    }

    #[test]
    fn ui_w22_replay_iris_one_ms_proof_rejects_wrong_neighbour_and_pruned_proof() {
        let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());let at=Instant::now();
        source_range(&l,at,0,40);
        closed(&l,0,0,1999);
        // Never use the derived boundary to relax the raw 51ms rejection.
        assert!(l.append_closed(&closed_row(&l,1,2050,3999)).is_err());
        closed(&l,1,2001,3999); // 2ms raw gap permitted; not the exact next frame
        let mut state=l.state.lock().unwrap();
        assert_eq!(proved_replay_segment_end(&state,0),1999);
        state.closed[1].start_ms=2000;
        assert_eq!(proved_replay_segment_end(&state,0),2000);
        state.closed[1].seq=2; // synthetic non-contiguous state; normal append rejects it
        assert_eq!(proved_replay_segment_end(&state,0),1999);
        assert_eq!(select_replay_span(&proved_replay_spans(&state),0,3999).unwrap_err(),
            "Requested replay interval contains a gap");
        state.closed[1].seq=1;
        while state.accepted_source_ms.front().is_some_and(|&ms|ms<2000){state.accepted_source_ms.pop_front();}
        assert_eq!(proved_replay_segment_end(&state,0),1999);
    }

    #[test]
    fn ui_w19_replay_late_receipt_and_two_queued_closes_keep_recording() {
        let dir = tempfile::tempdir().unwrap();
        let l = ledger(dir.path());
        let at = Instant::now();
        source_range(&l, at, 0, 23);
        closed(&l, 0, 0, 2000);
        source_range(&l, at, 24, 65);
        closed(&l, 1, 2000, 4000);
        closed(&l, 2, 4000, 6000);
        let state = l.state.lock().unwrap();
        assert_eq!((state.next_seq, state.last_end, state.latest_ms), (3, Some(6000), 6500));
        assert_eq!(current_closed_replay_ms(&state), 6000);
        assert!(!state.ended && state.error.is_none());
    }

    #[test]
    fn ui_w19_replay_receipt_ahead_unlocks_for_real_source_feed() {
        let dir = tempfile::tempdir().unwrap();
        let l = ledger(dir.path());
        let at = Instant::now();
        source_range(&l, at, 0, 19);
        let row = closed_row(&l, 0, 0, 2000);
        let (entered, started) = std::sync::mpsc::channel();
        let (result, done) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                entered.send(()).unwrap();
                let append = l.append_closed_until(&row, Instant::now() + Duration::from_secs(2));
                result.send(append).unwrap();
            });
            started.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(matches!(done.recv_timeout(Duration::from_millis(15)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            assert!(l.state.lock().unwrap().closed.is_empty());
            source_range(&l, at, 20, 20);
            assert_eq!(done.recv_timeout(Duration::from_secs(1)).unwrap(), Ok(()));
        });
        assert!(l.healthy());
    }

    #[test]
    fn ui_w19_replay_future_drift_eviction_and_segment_gap_fail_without_advancing() {
        let dir = tempfile::tempdir().unwrap();
        let l = ledger(dir.path());
        let at = Instant::now();
        source_range(&l, at, 0, 20);
        let drift = closed_row(&l, 0, 0, 2151);
        assert!(l.append_closed(&drift).is_err());
        let early = closed_row(&l, 0, 0, 2100);
        assert_eq!(l.append_closed_until(&early, Instant::now()).unwrap_err(),
            "Timed out verifying replay segment source");
        { let s = l.state.lock().unwrap(); assert_eq!((s.next_seq, s.pts_origin), (0, None)); }
        closed(&l, 0, 0, 2000);
        source_range(&l, at, 21, 40);
        assert!(l.append_closed(&closed_row(&l, 1, 2051, 4000)).is_err());
        closed(&l, 1, 2050, 4000);
        source_range(&l, at, 41, 405);
        assert!(l.append_closed(&closed_row(&l, 2, 4000, 6000)).is_err());
        let s = l.state.lock().unwrap();
        assert_eq!((s.next_seq, s.last_end), (2, Some(4000)));
        assert!(s.accepted_source_ms.front().copied().unwrap() > 4000);
        assert!(s.accepted_source_ms.len() <= MAX_SOURCE_SAMPLES);
    }

    #[test]
    fn ui_w19_replay_no_cross_instance_or_coverage_over_a_real_gap() {
        let dir = tempfile::tempdir().unwrap();
        let a = ledger(dir.path());
        let other = tempfile::tempdir().unwrap();
        let b = ReplayLedger::new(other.path().to_owned(), "ring_778_".into());
        let at = Instant::now();
        source_range(&a, at, 0, 20);
        let row = closed_row(&a, 0, 0, 2000);
        assert_eq!(b.append_closed(&row).unwrap_err(), "Foreign replay segment");
        let own = closed_row(&b, 0, 0, 2000);
        assert!(b.append_closed_until(&own, Instant::now()).is_err());
        assert!(b.state.lock().unwrap().accepted_source_ms.is_empty());
        assert!(a.note_source_frame(at + Duration::from_millis(2151), 2_152_000_000).is_err());
        assert!(a.append_closed(&row).is_err());
        assert!(!a.healthy());
    }

    #[test]
    fn ui_w19_replay_early_wait_wakes_on_stop_or_end() {
        for stop in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let l = ledger(dir.path());
            let at = Instant::now();
            source_range(&l, at, 0, 19);
            let row = closed_row(&l, 0, 0, 2000);
            let (entered, started) = std::sync::mpsc::channel();
            let (result, done) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    entered.send(()).unwrap();
                    result.send(l.append_closed_until(&row, Instant::now() + Duration::from_secs(2))).unwrap();
                });
                started.recv_timeout(Duration::from_secs(1)).unwrap();
                assert!(matches!(done.recv_timeout(Duration::from_millis(15)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
                if stop { l.stop_source(); } else { l.finish(); }
                assert_eq!(done.recv_timeout(Duration::from_secs(1)).unwrap().unwrap_err(),
                    if stop { REPLAY_SOURCE_STOPPED } else { "Replay source ended before segment verification" });
            });
            assert!(l.state.lock().unwrap().closed.is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ui_w19_replay_grant_revocation_retires_bound_source() {
        let dir = tempfile::tempdir().unwrap();
        let l = ledger(dir.path());
        let at = Instant::now();
        let grant = CaptureGrant::new(scope(2, 3, 4, "DSI-1"), at);
        let old = grant.clone();
        grant.bind_replay_source(&l).unwrap();
        source_range(&l, at, 0, 19);
        old.revoke();
        assert!(!grant.valid());
        assert!(l.admit_at(30, at + Duration::from_millis(1900)).is_err());
        let row = closed_row(&l, 0, 0, 2000);
        assert_eq!(l.append_closed_until(&row, Instant::now()).unwrap_err(), REPLAY_SOURCE_STOPPED);
        // Production drains the private receipt pipe after revocation, but
        // neither a trailing row nor a late feed report can advance the cut.
        l.append_closed(&row).unwrap();
        l.note_source_frame(at + Duration::from_millis(2000), 2_001_000_000).unwrap();
        let state = l.state.lock().unwrap();
        assert!(state.source_stopped && state.closed.is_empty() && state.error.is_none());
        assert_eq!((state.next_seq, state.latest_ms), (0, 1900));
    }

    #[test]
    fn ui_w19_replay_exact_dual_thirty_second_pins_use_delayed_real_source_closes() {
        let dir = tempfile::tempdir().unwrap();
        let l = ledger(dir.path());
        let at = Instant::now();
        source_range(&l, at, 0, 351);
        for seq in 0..17 { closed(&l, seq, seq * 2000, (seq + 1) * 2000); }
        let a = l.admit_at(30, at + Duration::from_millis(35100)).unwrap();
        source_range(&l, at, 352, 371);
        let b = l.admit_at(30, at + Duration::from_millis(37100)).unwrap();
        assert_eq!((a.begin, a.end, b.begin, b.end), (5100, 35100, 7100, 37100));
        assert_eq!(l.state.lock().unwrap().readers, 2);
        closed(&l, 17, 34000, 36000);
        let a_sections = a.wait_closed().unwrap();
        assert_eq!((a_sections[0].seq, a_sections.last().unwrap().seq), (2, 17));
        source_range(&l, at, 372, 383);
        closed(&l, 18, 36000, 38000);
        let b_sections = b.wait_closed().unwrap();
        assert_eq!((b_sections[0].seq, b_sections.last().unwrap().seq), (3, 18));
        drop(a);
        drop(b);
        assert_eq!(l.state.lock().unwrap().readers, 0);
        assert!(l.healthy());
    }
    #[test]
    fn m26o_recent_replay_clamps_to_last_proved_suffix_not_csv_tolerance() {
        let dir = tempfile::tempdir().unwrap();
        let l = ledger(dir.path());
        let at = Instant::now();
        source_range(&l, at, 0, 320);
        for seq in 0..16 {
            let begin = seq * 2000 + if seq == 13 { 20 } else { 0 };
            closed(&l, seq, begin, (seq + 1) * 2000);
        }
        let now = at + Duration::from_millis(32_000);
        let read = l.admit_at(30, now).unwrap();
        assert_eq!((read.begin, read.end), (26_020, 32_000));
        assert_eq!(current_recently_closed_replay_ms(&l.state.lock().unwrap()), 5980);
        assert_eq!(read.wait_closed().unwrap().iter().map(|s| s.seq).collect::<Vec<_>>(), [13,14,15]);
        assert_eq!(select_replay_span(&proved_replay_spans(&l.state.lock().unwrap()), 2000, 32_000)
            .unwrap_err(), "Requested replay interval contains a gap");
        // The next file exists in this private fixture but has no close receipt.
        let _unsealed = closed_row(&l, 16, 32_000, 34_000);
        source_range(&l, at, 321, 321);
        let pending = l.admit_at(30, now + Duration::from_millis(100)).unwrap();
        assert_eq!((pending.begin, pending.end), (26_020, 32_100));
        l.stop_source();
        assert_eq!(pending.wait_closed().unwrap_err(), "Capture ended before requested replay interval sealed");
        assert_eq!(read.end - read.begin, 5980); // already sealed exact interval only
    }

    #[test]
    fn m26o_late_close_cannot_bridge_a_gap_or_rebind_a_ticket_to_the_next_session() {
        let dir = tempfile::tempdir().unwrap();
        let l = ledger(dir.path());
        let at = Instant::now();
        source_range(&l, at, 0, 21);
        closed(&l, 0, 0, 2000);
        let pin = l.admit_at(30, at + Duration::from_millis(2100)).unwrap();
        source_range(&l, at, 22, 40);
        closed(&l, 1, 2010, 4000);
        // This ticket predates the late seal: it must fail, not move the
        // chosen press time or silently truncate an already admitted ticket.
        assert_eq!(pin.wait_closed().unwrap_err(), "Requested replay interval contains a gap");
        let next = l.admit_at(30, at + Duration::from_millis(4000)).unwrap();
        assert_eq!((next.begin, next.end), (2010, 4000));
        assert_eq!(next.wait_closed().unwrap().len(), 1);
        assert!(l.note_source_frame(at + Duration::from_millis(4500), 4_501_000_000).is_err());
        assert!(l.admit_at(30, at + Duration::from_millis(4500)).is_err());
        let other = tempfile::tempdir().unwrap();
        let restart = ledger(other.path());
        source_range(&restart, at, 0, 10);
        closed(&restart, 0, 0, 1000);
        let fresh = restart.admit_at(30, at + Duration::from_millis(1000)).unwrap();
        assert_eq!((fresh.begin, fresh.end), (0, 1000));
        assert!(!Arc::ptr_eq(&fresh.ledger, &pin.ledger));
        assert_eq!(fresh.wait_closed().unwrap()[0].path.parent(), Some(other.path()));
    }

    #[test]
    fn m25g_saved_clip_label_does_not_round_a_short_receipt_up_to_thirty() {
        for (ms, expected) in [(1, "0.001"), (2099, "2.099"), (29_950, "29.950"),
            (29_999, "29.999"), (30_000, "30")] {
            assert_eq!(saved_clip_seconds(ms), expected);
        }
    }

    #[test]
    fn m25g_recent_readback_retires_stale_seal_and_recovers_after_rollover() {
        let source = ledger(Path::new("memory-only"));
        let at = Instant::now();
        source_range(&source, at, 0, 20);
        {
            let mut state = source.state.lock().unwrap();
            assert_eq!(current_recently_closed_replay_ms(&state), 0);
            state.closed.push_back(memory_segment(0, 0, 2000, at));
            state.next_seq = 1;
            state.last_end = Some(2000);
            assert_eq!(current_recently_closed_replay_ms(&state), 2000);
        }

        source_range(&source, at, 21, 41);
        {
            let state = source.state.lock().unwrap();
            assert_eq!(current_recently_closed_replay_ms(&state), 2000);
        }
        source_range(&source, at, 42, 42);
        {
            let mut state = source.state.lock().unwrap();
            assert_eq!(current_closed_replay_ms(&state), 2000); // inventory is still sealed
            assert_eq!(current_recently_closed_replay_ms(&state), 0); // not recent from this source
            state.closed.push_back(memory_segment(1, 2000, 4000, at));
            state.closed.pop_front();
            state.next_seq = 2;
            state.last_end = Some(4000);
            assert_eq!(current_recently_closed_replay_ms(&state), 2000);
        }

        let read = source.admit_at(30, at + Duration::from_millis(4200)).unwrap();
        assert_eq!((read.begin, read.end), (2000, 4200));
        source.stop_source();
        assert!(source.admit_at(30, at + Duration::from_millis(4200)).is_err());
        assert_eq!(read.wait_closed().err(), Some("Capture ended before requested replay interval sealed"));
        let successor = ledger(Path::new("memory-only-next-session"));
        source_range(&successor, at, 0, 1);
        assert_eq!(current_recently_closed_replay_ms(&successor.state.lock().unwrap()), 0);
        let new_cut = successor.admit_at(30, at + Duration::from_millis(100)).unwrap();
        assert_eq!((new_cut.begin, new_cut.end), (0, 100));
        assert!(!read.ticket.as_ref().unwrap().source.ptr_eq(&new_cut.ticket.as_ref().unwrap().source));
    }

    #[test]
    fn m25g_concurrent_short_save_receipts_keep_their_own_scope_and_window() {
        let source = ledger(Path::new("memory-only"));
        let at = Instant::now();
        source_range(&source, at, 0, 20);
        let owner = scope(1, 2, 3, "synthetic-output");
        let other = scope(1, 2, 4, "synthetic-output");
        let first = source.admit_at(30, at + Duration::from_millis(2000)).unwrap();
        let first_ticket = first.ticket.as_ref().unwrap().clone();
        let permit = PublicationPermit::new();
        let mut status = AsyncSaveStatus::default();
        status.scoped_pending.insert(11, owner.clone());
        status.replay_reads.insert(11, first_ticket.clone());
        status.in_flight = 1;
        assert_eq!(status.check_replay_admission(&owner, &first_ticket, &permit), Err(REPLAY_SEGMENT_REQUESTED));

        {
            let mut state = source.state.lock().unwrap();
            state.closed.push_back(memory_segment(0, 0, 2000, at));
            state.next_seq = 1;
            state.last_end = Some(2000);
        }
        source_range(&source, at, 21, 21);
        let second = source.admit_at(30, at + Duration::from_millis(2100)).unwrap();
        let second_ticket = second.ticket.as_ref().unwrap().clone();
        assert_eq!(status.check_replay_admission(&owner, &second_ticket, &permit), Ok(()));
        assert_eq!((first.begin, first.end, second.begin, second.end), (0, 2000, 0, 2100));
        status.scoped_pending.insert(12, owner.clone());
        status.replay_reads.insert(12, second_ticket);
        status.in_flight = 2;
        let status = Mutex::new(status);
        let a = PathBuf::from("synthetic-a.mp4");
        let b = PathBuf::from("synthetic-b.mp4");
        let deliver = |job, scope: &RecordingScope, path: &PathBuf, ms| {
            record_scoped_save_receipt(&status, job, Some(scope.app_id), Some(path.clone()),
                Some(scope.clone()), Ok(Some(path.clone())), Some(ms), None)
        };
        deliver(12, &other, &b, 2100); // another launch cannot consume the exact pending job
        assert_eq!(status.lock().unwrap().in_flight, 2);
        deliver(12, &owner, &b, 2099); // completion order is not admission order
        deliver(12, &owner, &b, 2100); // duplicate completion cannot rewrite measured duration
        deliver(11, &owner, &a, 30_000); // cannot promote a short cut to "30 seconds"
        let status = status.lock().unwrap();
        assert_eq!(status.in_flight, 0);
        assert_eq!(status.pending_delivery.len(), 2);
        assert_eq!(status.completed[&12].duration_ms, Some(2099));
        assert!(status.completed[&11].result.is_err());
        assert_eq!(status.completed[&11].duration_ms, None);
    }

    #[test]
    fn ui_w10_rolling_two_admissions_freeze_distinct_cutoffs_without_sealing(){
        let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());
        let base=Instant::now();let wall=SystemTime::now();
        frame_range(&l,base,wall,0,20);closed(&l,0,0,2000);
        for seq in 1..17{frame_range(&l,base,wall,seq*20+1,(seq+1)*20);closed(&l,seq,seq*2000,(seq+1)*2000);}
        frame_range(&l,base,wall,341,351);
        let a=l.admit_at(30,base+Duration::from_millis(35100)).unwrap();
        assert_eq!((a.begin,a.end),(5100,35100));
        {let s=l.state.lock().unwrap();assert!(select_replay_span(&s.closed,a.begin,a.end).unwrap().is_none());assert_eq!(s.readers,1);}
        frame_range(&l,base,wall,352,360);closed(&l,17,34000,36000);
        frame_range(&l,base,wall,361,371);
        let b=l.admit_at(30,base+Duration::from_millis(37100)).unwrap();
        assert_eq!((b.begin,b.end),(7100,37100));
        let frozen=a.wait_closed().unwrap();
        assert_eq!((frozen.first().unwrap().seq,frozen.last().unwrap().seq),(2,17));
        frame_range(&l,base,wall,372,380);closed(&l,18,36000,38000);
        let second=b.wait_closed().unwrap();
        assert_eq!((second.first().unwrap().seq,second.last().unwrap().seq),(3,18));
        assert_eq!(l.state.lock().unwrap().readers,2);
        drop(a);drop(b);
        assert_eq!(l.state.lock().unwrap().readers,0);
        assert!(l.healthy()); // no stop/restart/renewal required
    }
    #[test]
    fn ui_w10_rolling_short_interval_requires_real_coverage_not_nominal_count() {
        let l = ledger(Path::new(""));
        let at = Instant::now();
        source_range(&l, at, 0, 31);
        let now = at + Duration::from_millis(3100);
        assert_eq!(l.admit_at(30, now).err(), Some("Replay has not closed a segment"));
        {
            let mut state = l.state.lock().unwrap();
            // Quota may have already retired the zero-origin prefix.
            state.closed.push_back(memory_segment(5, 1000, 2999, at));
            state.next_seq = 6;
            state.last_end = Some(2999);
        }
        // Retain the proven quota-trimmed prefix, but neither the shorter
        // nor full requested interval may replace the input-time cutoff.
        let short = l.admit_at(30, now).unwrap();
        assert_eq!((short.begin, short.end), (1000, 3100));
        // A full requested duration also waits for the exact live cut.
        let a = l.admit_at(2, now).unwrap();
        assert_eq!((a.begin, a.end), (1100, 3100));
        let exact = l.admit_at(1, now).unwrap();
        assert_eq!((exact.begin, exact.end), (2100, 3100));
        {
            let state = l.state.lock().unwrap();
            let spans = proved_replay_spans(&state);
            assert_eq!(spans[0].end_ms, 3000);
            // The retained prefix is available, but is not the later input-time cutoff.
            assert!(select_replay_span(&spans, short.begin, 3000).unwrap().is_some());
            assert!(select_replay_span(&spans, exact.begin, exact.end).unwrap().is_none());
            assert!(select_replay_span(&spans, short.begin, short.end).unwrap().is_none());
            assert!(select_replay_span(&spans, a.begin, a.end).unwrap().is_none());
            assert_eq!(state.closed[0].end_ms, 2999);
        }
        source_range(&l, at, 32, 40);
        {
            let mut state = l.state.lock().unwrap();
            state.closed.push_back(memory_segment(6, 3000, 4000, at));
            state.next_seq = 7;
            state.last_end = Some(4000);
        }
        let short_sealed = short.wait_closed().unwrap();
        assert_eq!(short_sealed.iter().map(|s| s.seq).collect::<Vec<_>>(), [5, 6]);
        assert_eq!(short_sealed[0].end_ms, 3000);
        assert_eq!((short.begin, short.end), (1000, 3100));
        drop(short);
        let frozen = a.wait_closed().unwrap();
        assert_eq!(frozen.iter().map(|s| s.seq).collect::<Vec<_>>(), [5, 6]);
        assert_eq!(frozen[0].end_ms, 3000);
        assert_eq!((a.begin, a.end), (1100, 3100));
        let frozen_exact = exact.wait_closed().unwrap();
        assert_eq!(frozen_exact.iter().map(|s| s.seq).collect::<Vec<_>>(), [5, 6]);
        assert_eq!(frozen_exact[0].end_ms, 3000);
        assert_eq!((exact.begin, exact.end), (2100, 3100));
    }

    #[test]
    fn w41_replay_cold_first_fragment_wait_is_bounded_and_never_reopens_evicted_prefix() {
        let l = ledger(Path::new("memory-only"));
        let at = Instant::now();
        let first_cut = u64::from(LIVE_SEGMENT_SECS) * 1000;
        let samples = first_cut / 100;
        source_range(&l, at, 0, samples);
        let cold = l.admit_at(30, at + Duration::from_millis(first_cut)).unwrap();
        assert_eq!((cold.begin, cold.end), (0, first_cut));
        assert!(l.state.lock().unwrap().closed.is_empty());
        drop(cold);
        source_range(&l, at, samples + 1, samples + 1);
        assert_eq!(l.admit_at(30, at + Duration::from_millis(first_cut + 100)).err(),
            Some("Replay has not closed a segment"));
        let mut s = l.state.lock().unwrap();
        s.closed.push_back(memory_segment(0, 0, first_cut, at));
        s.next_seq = 1;
        s.last_end = Some(first_cut);
        s.closed.clear();
        drop(s);
        assert_eq!(l.admit_at(1, at + Duration::from_millis(first_cut + 100)).err(),
            Some("Replay has not closed a segment"));
    }

    fn memory_segment(seq: u64, start_ms: u64, end_ms: u64, closed_at: Instant) -> ClosedReplaySegment {
        ClosedReplaySegment { seq, start_ms, end_ms, closed_at, path: PathBuf::new(),
            stamp: TrimSourceStamp { len: 1, modified: UNIX_EPOCH, #[cfg(unix)] unix: (0, 0, 0, 0) } }
    }

    #[test]
    fn ui_w37_same_source_segment_links_once_even_if_index_fails() {
        let at = Instant::now();
        let l = ledger(Path::new(""));
        let separate = ledger(Path::new(""));
        for source in [&l, &separate] {
            source_range(source, at, 0, 40);
            let mut state = source.state.lock().unwrap();
            state.closed.push_back(memory_segment(0, 0, 2000, at));
            state.closed.push_back(memory_segment(1, 2000, 4000, at));
            state.next_seq = 2;
            state.last_end = Some(4000);
        }
        let now = at + Duration::from_millis(4000);
        let a = l.admit_at(30, now).unwrap();
        let b = l.admit_at(1, now).unwrap();
        // A moving cut in the same tail gets a distinct ticket, but the
        // worker must still reserve the actual physical fragment.
        let second_tail = b.ticket.as_ref().unwrap();
        let first_tail = a.ticket.as_ref().unwrap();
        let owner = scope(2, 3, 4, "synthetic");
        let mut status = AsyncSaveStatus::default();
        status.scoped_pending.insert(8, owner.clone());
        status.replay_reads.insert(8, Arc::clone(first_tail));
        assert!(status.replay_interval_pending(&owner, first_tail));
        assert!(!status.replay_interval_pending(&owner, second_tail));
        let mut different_owner = owner.clone();
        different_owner.account += 1;
        assert!(!status.replay_interval_pending(&different_owner, first_tail));

        let seq = a.wait_closed().unwrap().last().unwrap().seq;
        let second_seq = b.wait_closed().unwrap().last().unwrap().seq;
        assert_eq!(seq, second_seq);
        let failed = ReplaySegmentSave::claim(&l, seq).unwrap();
        assert_eq!(ReplaySegmentSave::claim(&l, second_seq).err(), Some(REPLAY_SEGMENT_REQUESTED));
        drop(failed); // pre-link failure permits retry
        let mut retry = ReplaySegmentSave::claim(&l, seq).unwrap();
        retry.mark_linked(); // link is final even when owner index verification fails
        drop(retry);
        assert_eq!(l.admit_at(30, now).err(), Some(REPLAY_SEGMENT_REQUESTED));
        assert_eq!(ReplaySegmentSave::claim(&l, seq).err(), Some(REPLAY_SEGMENT_REQUESTED));
        assert!(ReplaySegmentSave::claim(&separate, seq).is_ok());
        assert!(ReplaySegmentSave::claim(&l, 0).is_ok());
    }

    #[test]
    fn ui_w37_manual_switch_waits_for_the_old_terminal_receipt() {
        let mut mgr = RecordingManager::in_memory_for_test(RecordingConfig::default(), BackendCaps::default());
        let owner = scope(2, 3, 4, "synthetic");
        mgr.observe_running_scope(Some(owner.clone()));
        mgr.state = RecordingState::Saving;
        let permit = PublicationPermit::new();
        {
            let mut status = mgr.async_save.lock().unwrap();
            status.in_flight = 1;
            status.scoped_pending.insert(8, owner.clone());
            status.save_permits.insert(8, permit.clone());
        }
        assert_eq!(mgr.authorize_scope(&owner).err(), Some("Wait for the manual recording to finish saving"));
        assert!(permit.valid());
        assert!(mgr.capture_scope.is_none());
        assert!(mgr.save_receipt(&owner, 8).is_none());
        record_scoped_save_receipt(&mgr.async_save, 8, Some(owner.app_id), None,
            Some(owner.clone()), Err("Synthetic encoder failure"), None, None);
        assert!(mgr.save_receipt(&owner, 8).unwrap().result.is_err());
        assert!(mgr.authorize_scope(&owner).is_ok());
    }
    #[test]
    fn ui_w10_rolling_foreign_duplicate_gap_and_clock_step_are_rejected(){
        let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());let base=Instant::now();let wall=SystemTime::now();
        frame_range(&l,base,wall,0,20);closed(&l,0,0,2000);
        assert!(l.append_closed("ring_999_000001.ts,2.000,4.000").is_err());
        assert!(l.append_closed("ring_777_000000.ts,0.000,2.000").is_err());
        assert!(l.append_closed("../ring_777_000001.ts,2.000,4.000").is_err());
        frame_range(&l,base,wall,21,40);
        let name=format!("{PREFIX}000001.ts");fs::write(dir.path().join(&name),b"fixture").unwrap();
        assert!(l.append_closed(&format!("{name},2.500,4.000")).is_err());
        assert!(l.note_frame(base+Duration::from_millis(4100),wall+Duration::from_millis(4500)).is_err());
        assert!(l.admit_at(30,base+Duration::from_millis(4100)).is_err());assert!(!l.healthy());

        // Zero-byte closed .ts segment must fail immediately without advancing
        // next_seq/last_end/closed, marking the ledger unhealthy with a known key.
        let dir_zero = tempfile::tempdir().unwrap();
        let l_zero = ledger(dir_zero.path());
        frame_range(&l_zero, base, wall, 0, 40);
        closed(&l_zero, 0, 0, 2000);
        let empty_name = format!("{PREFIX}000001.ts");
        fs::write(dir_zero.path().join(&empty_name), b"").unwrap();
        let zero_err = l_zero.append_closed(&format!("{empty_name},2.000,4.000")).unwrap_err();
        assert_eq!(zero_err, "Replay stopped: storage quota or segment integrity error");
        assert_eq!(capture_reason_key(zero_err, CaptureStatusKind::ReplayFailure), zero_err);
        {
            let s = l_zero.state.lock().unwrap();
            assert_eq!(s.next_seq, 1);
            assert_eq!(s.last_end, Some(2000));
            assert_eq!(s.closed.len(), 1);
            assert_eq!(s.error, Some(zero_err));
        }
        assert!(!l_zero.healthy());
        assert_eq!(l_zero.failure_reason(), Some(zero_err));
        assert!(l_zero.admit_at(30, base + Duration::from_millis(4000)).is_err());

        // Recheck path: segment becomes 0 bytes while append_closed_until waits.
        let dir_recheck = tempfile::tempdir().unwrap();
        let l_recheck = ledger(dir_recheck.path());
        source_range(&l_recheck, base, 0, 19);
        let seg0 = format!("{PREFIX}000000.ts");
        fs::write(dir_recheck.path().join(&seg0), b"fixture-0").unwrap();
        let (entered, started) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let l_ref = &l_recheck;
            let row = format!("{seg0},0.000,2.000");
            scope.spawn(move || {
                entered.send(()).unwrap();
                done_tx.send(l_ref.append_closed_until(&row, Instant::now() + Duration::from_secs(2))).unwrap();
            });
            started.recv_timeout(Duration::from_secs(1)).unwrap();
            std::thread::sleep(Duration::from_millis(15));
            fs::write(dir_recheck.path().join(&seg0), b"").unwrap();
            l_recheck.note_source_frame(base + Duration::from_millis(2000), 1_000_000 + 20 * 100_000_000).unwrap();
        });
        let recheck_err = done_rx.recv_timeout(Duration::from_secs(1)).unwrap().unwrap_err();
        assert_eq!(recheck_err, "Replay stopped: storage quota or segment integrity error");
        {
            let s = l_recheck.state.lock().unwrap();
            assert_eq!(s.next_seq, 0);
            assert_eq!(s.last_end, None);
            assert!(s.closed.is_empty());
            assert_eq!(s.error, Some(recheck_err));
        }
        assert!(!l_recheck.healthy());
    }

    #[test]
    fn m29x_same_second_ring_prefixes_are_unique_and_isolate_foreign_segments() {
        let p1 = next_ring_segment_prefix(42);
        let p2 = next_ring_segment_prefix(42);
        let p3 = next_ring_segment_prefix(43);
        assert_ne!(p1, p2);
        assert_ne!(p1, p3);
        assert_ne!(p2, p3);
        for prefix in [&p1, &p2, &p3] {
            assert!(is_ring_segment_extension(Path::new(&format!("{prefix}000000.ts"))));
        }
        let dir = tempfile::tempdir().unwrap();
        let next_ledger = Arc::new(ReplayLedger::new(dir.path().to_owned(), p2.clone()));
        let now = Instant::now();
        source_range(&next_ledger, now, 0, 20);
        let old_seg = format!("{p1}000000.ts");
        fs::write(dir.path().join(&old_seg), b"old-session-segment").unwrap();
        assert_eq!(
            next_ledger.append_closed(&format!("{old_seg},0.000,2.000")),
            Err("Foreign replay segment")
        );
        assert!(next_ledger.state.lock().unwrap().closed.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m29x_covered_save_failure_clears_covered_scope() {
        assert!(find_executable_in_path("ffprobe").is_some(), "needs ffprobe");
        let root = tempfile::tempdir().unwrap();
        let (mut m, owner, l, _) = w50_cover_setup(root.path(), Some(b"fixture"));
        m.backend_override.as_mut().unwrap().recorder = Some(RecorderBackend::NativeGameCaptureFfmpeg {
            ffmpeg: PathBuf::from("synthetic-ffmpeg"),
            encoder: VideoEncoder::Mpeg4,
        });
        m.fence_replay_offer_for_cover(&owner);
        assert_eq!(m.covered_replay_scope(), Some(&owner));
        let offer_permit = m.cover_offer.as_ref().unwrap().permit.clone();
        // Expire source history so restrict_cover_tail(1) fails after cover_offer.take().
        l.state.lock().unwrap().accepted_source_ms.clear();
        assert_eq!(
            m.save_covered_replay_scoped(&owner, 1).err(),
            Some("Replay source coverage expired")
        );
        assert!(m.cover_offer.is_none());
        assert!(m.covered.is_none());
        assert!(m.covered_replay_scope().is_none());
        assert!(!offer_permit.valid());
        m.observe_covered_scope(&owner);
        assert!(m.covered_replay_scope().is_none());
    }
    #[test]
    fn ui_w12_sealed_tail_does_not_wait_for_or_admit_post_cover_frames(){
        let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());
        let base=Instant::now();let wall=SystemTime::now();
        assert!(l.seal_closed_prefix().is_err());
        frame_range(&l,base,wall,0,20);closed(&l,0,0,2000);
        frame_range(&l,base,wall,21,25);
        let pin=l.seal_closed_prefix().unwrap();
        assert_eq!((pin.begin,pin.end),(0,2000));
        l.fail("source revoked");
        let tail=pin.shorter_sealed_tail(1).unwrap();
        assert_eq!((tail.begin,tail.end),(1000,2000));
        assert_eq!(tail.wait_closed().unwrap().iter().map(|s|s.seq).collect::<Vec<_>>(),[0]);
        assert!(l.admit(30).is_err());
    }
    #[test]
    fn w52_replay_audio_short_tail_requires_real_overlap_before_admission() {
        let origin=9_000_000_000;
        let window=|start:u64,end:u64|ReplayAudioWindow{
            generation:0,origin_ns:origin,start_ns:origin+start*1_000_000,end_ns:origin+end*1_000_000,
        };
        for live in [false,true] {
            assert!(!window(40,60).covers(origin,0,20,30_000,live),
                "startup head allowance cannot be entirely after the video");
            assert!(!window(30,60).covers(origin,0,40,30_000,live),
                "token overlap is not a short AV clip");
            assert!(window(20,60).covers(origin,0,40,30_000,live));
            assert!(!window(0,1).covers(origin,0,20,30_000,live));
        }
        assert!(window(0,20).covers(origin,0,40,30_000,true));
        assert!(!window(0,20).covers(origin,0,40,30_000,false));
        assert!(!window(0,20).covers(origin,0,41,30_000,true));
        assert!(!window(0,40).covers(origin+1,0,40,30_000,true));
    }

    #[test]
    fn w52_replay_cut_refuses_interior_gap_and_unproved_short_end() {
        let clean=[100,133,166,199];
        assert!(replay_pts_span_valid(&clean,100,232));
        assert!(replay_pts_span_valid(&[100,250],100,400)); // existing exact bound
        for pts in [vec![100,251],vec![100,100,133],vec![100,99,133],vec![]] {
            assert!(!replay_pts_span_valid(&pts,100,400));
        }
        assert!(!replay_pts_span_valid(&[251,280],100,300));
        assert!(!replay_pts_span_valid(&[100,133],100,284));
        let source=|pts:&[u64]|ReplaySourceCoverage{pts_ms:pts.into()};
        for audio in [false,true] {
            assert_eq!(replay_export_cut(&source(&clean),100,232,100,audio),Some((0,132)));
            assert!(replay_export_cut(&source(&[100,251,280]),100,300,100,audio).is_none());
            assert!(replay_export_cut(&source(&[100,133]),100,284,100,audio).is_none());
        }
    }

    #[test]
    fn w52_replay_old_complete_audio_ticket_is_frozen_but_pending_edge_cannot_cross_rejoin() {
        let l=ledger(Path::new("memory-only"));
        let now=Instant::now();
        let origin=9_000_000_000;
        for ms in (0..=30_000).step_by(100) {
            l.note_source_frame(now,origin+ms*1_000_000).unwrap();
        }
        let initial=ReplayAudioWindow{generation:0,origin_ns:origin,start_ns:origin,
            end_ns:origin+30_000_000_000};
        {
            let mut state=l.state.lock().unwrap();
            for seq in 0..15 {state.closed.push_back(memory_segment(seq,seq*2000,(seq+1)*2000,now));}
            state.next_seq=15;state.last_end=Some(30_000);
            state.fixture_audio=Some(Ok(initial));
        }
        let complete=l.admit_at(30,now).unwrap();
        let frozen=complete.wait_closed().unwrap();
        assert_eq!((complete.begin,complete.end),(0,30_000));
        assert_eq!(frozen.len(),15);
        assert_eq!(complete.ticket.as_ref().unwrap().pending_audio_generation,None);
        l.state.lock().unwrap().fixture_audio=Some(Ok(ReplayAudioWindow{
            end_ns:initial.end_ns-20_000_000,..initial}));
        let pending=l.admit_at(30,now).unwrap();
        assert_eq!(pending.ticket.as_ref().unwrap().pending_audio_generation,Some(0));
        {
            let mut state=l.state.lock().unwrap();
            state.fixture_audio=Some(Err(REPLAY_AUDIO_REBUILDING)); // route paused, no sound proof
            let ticket=pending.ticket.as_ref().unwrap();
            ticket.deadline.set(now+Duration::from_secs(6)).unwrap();
            assert!(ticket.proved_segments(&state,now).unwrap().is_none());
            assert_eq!(complete.ticket.as_ref().unwrap().proved_segments(&state,now).unwrap().unwrap().len(),15);
            state.fixture_audio=Some(Err("game playback is muted"));
            assert_eq!(ticket.proved_segments(&state,now).unwrap_err(),"game playback is muted");
            assert_eq!(state.audio_admission(0,30_000,30_000,false,false).unwrap_err(),"game playback is muted");
            // A different source/episode observation cannot finish the old
            // pending edge. The previous immutable seal still owns its bytes.
            state.fixture_audio=Some(Ok(ReplayAudioWindow{generation:1,origin_ns:origin,
                start_ns:origin+30_001_000_000,end_ns:origin+30_021_000_000}));
            assert_eq!(ticket.proved_segments(&state,now).unwrap_err(),"Replay game audio continuity was interrupted");
            assert_eq!(complete.ticket.as_ref().unwrap().proved_segments(&state,now).unwrap().unwrap().len(),15);
        }
        let mut first=ReplaySegmentSave::claim(&l,frozen.last().unwrap().seq).unwrap();
        first.mark_linked();
        assert!(l.admit_at(30,now).is_err()); // not another old/partial episode
        assert_eq!(ReplaySegmentSave::claim(&l,frozen.last().unwrap().seq).err(),Some(REPLAY_SEGMENT_REQUESTED));
        assert!(complete.wait_closed_while(&||false).is_err(),"revocation still dominates a frozen interval");
        // A new fully proved episode can save the next physical fragment
        // without stealing the already linked old tail or shortening across
        // the gap. The final fragment may itself be a short close receipt.
        for ms in (30_100..=60_100).step_by(100) {
            l.note_source_frame(now,origin+ms*1_000_000).unwrap();
        }
        {
            let mut state=l.state.lock().unwrap();
            for seq in 15..30 {state.closed.push_back(memory_segment(seq,seq*2000,(seq+1)*2000,now));}
            state.closed.push_back(memory_segment(30,60_000,60_100,now));
            state.next_seq=31;state.last_end=Some(60_100);
            state.fixture_audio=Some(Ok(ReplayAudioWindow{generation:1,origin_ns:origin,
                start_ns:origin+30_100_000_000,end_ns:origin+60_100_000_000}));
        }
        let next=l.admit_at(30,now).unwrap();
        assert_eq!((next.begin,next.end),(30_100,60_100));
        let selected=next.wait_closed().unwrap();
        assert_eq!(selected.last().unwrap().seq,30);
        assert!(ReplaySegmentSave::claim(&l,30).is_ok());
        assert_eq!(complete.wait_closed().unwrap().last().unwrap().seq,14);
    }
    #[test]
    fn w52_replay_audio_rejoin_blocks_open_gap_until_full_current_window() {
        let l=ledger(Path::new("memory-only"));
        let now=Instant::now();
        let origin=9_000_000_000;
        for ms in [0,33,66,99,132] {
            l.note_source_frame(now+Duration::from_millis(ms),origin+ms*1_000_000).unwrap();
        }
        // Actual admit_window: Video-only is not an unavailable audio stream.
        assert!(l.admit_at(30,now+Duration::from_millis(132)).is_ok());
        l.state.lock().unwrap().fixture_audio=Some(Err(REPLAY_AUDIO_REBUILDING));
        assert!(l.admit_at(30,now+Duration::from_millis(132)).is_err());
        let first=ReplayAudioWindow{generation:0,origin_ns:origin,start_ns:origin,end_ns:origin+120_000_000};
        l.state.lock().unwrap().fixture_audio=Some(Ok(first));
        let pending=l.admit_at(30,now+Duration::from_millis(132)).unwrap();
        assert_eq!(pending.ticket.as_ref().unwrap().pending_audio_generation,Some(0));
        drop(pending);
        let resumed=ReplayAudioWindow{generation:1,origin_ns:origin,start_ns:origin+100_000_000,end_ns:origin+132_000_000};
        l.state.lock().unwrap().fixture_audio=Some(Ok(resumed));
        assert!(l.admit_at(30,now+Duration::from_millis(132)).is_err());
        // New episode must contain the complete requested 30s; exact start
        // and end are on the original timeline, never shortened across gap.
        let full=ReplayAudioWindow{end_ns:origin+30_100_000_000,..resumed};
        let mut s=l.state.lock().unwrap();
        s.fixture_audio=Some(Ok(full));
        assert!(s.audio_admission(0,30_000,30_000,false,false).is_err());
        assert!(s.audio_admission(100,30_099,30_000,false,false).is_err());
        assert_eq!(s.audio_admission(100,30_100,30_000,false,false).unwrap(),None);
        assert!(s.audio_admission(100,30_101,30_000,false,false).is_err());
        assert_eq!(s.audio_admission(100,30_101,30_000,true,false).unwrap(),Some(1));
        let wrong_origin=ReplayAudioWindow{origin_ns:origin+1,..full};
        s.fixture_audio=Some(Ok(wrong_origin));
        assert!(s.audio_admission(100,30_100,30_000,false,true).is_err());
        drop(s);

        #[cfg(target_os = "linux")]
        for duration in [29_999u64,30_000] {
            let tmp=tempfile::tempdir().unwrap();
            let (mut manager,owner,live,_grant)=w50_cover_setup(tmp.path(),None);
            let origin=1_000_000u64;
            manager.ring.as_mut().unwrap().expected_audio=true;
            let original_frame=live.state.lock().unwrap().last_frame.take();
            {
                let mut state=live.state.lock().unwrap();
                state.fixture_audio=Some(Err(REPLAY_AUDIO_REBUILDING));
            }
            let phase=||manager.scope_capability_readback(&owner).unwrap();
            assert_eq!(phase().phase,RecordingReadbackPhase::Starting);
            live.state.lock().unwrap().last_frame=original_frame;
            assert_eq!(phase().phase,RecordingReadbackPhase::Starting); // no proved previous episode
            live.state.lock().unwrap().fixture_audio_rejoining=true;
            assert_eq!(phase().phase,RecordingReadbackPhase::RebuildingGameAudio);
            assert_eq!(phase().sealed_replay_ms,Some(0));
            assert!(live.admit_at(30,Instant::now()).is_err());
            // A known terminal fault is tested on a distinct admitted
            // source; it never returns to the earlier rejoin episode.
            for reason in ["game playback changed audio output","game playback is muted","fixture private failure"] {
                let ended_root=tempfile::tempdir().unwrap();
                let (mut ended,ended_owner,ended_live,_)=w50_cover_setup(ended_root.path(),Some(b"ended-fixture"));
                ended.ring.as_mut().unwrap().expected_audio=true;
                ended_live.state.lock().unwrap().fixture_audio=Some(Ok(ReplayAudioWindow {
                    generation:0,origin_ns:origin,start_ns:origin,end_ns:origin+2_500_000_000,
                }));
                let old=ended_live.admit_at(30,Instant::now()).unwrap();
                ended_live.state.lock().unwrap().fixture_audio=Some(Err(reason));
                ended_live.fail(reason);
                let failed=ended.scope_capability_readback(&ended_owner).unwrap();
                assert_eq!(failed.phase,RecordingReadbackPhase::Failed{reason});
                assert_eq!(failed.sealed_replay_ms,Some(0));
                assert!(old.wait_closed().is_err());
                assert!(ended_live.admit_at(30,Instant::now()).is_err());
            }

            let end=100+duration;
            for ms in (2600..=30_000u64).step_by(100) {
                live.note_source_frame(Instant::now(),origin+ms*1_000_000).unwrap();
            }
            live.note_source_frame(Instant::now(),origin+end*1_000_000).unwrap();
            {
                let mut state=live.state.lock().unwrap();
                state.fixture_audio=Some(Ok(ReplayAudioWindow {
                    generation:1, origin_ns:origin, start_ns:origin+100_000_000,
                    end_ns:origin+end*1_000_000,
                }));
                for seq in 0..15 {
                    let start=100+seq*2_000;
                    state.closed.push_back(memory_segment(seq,start,(start+2_000).min(end),Instant::now()));
                }
                state.next_seq=15;
                state.last_end=Some(end);
            }
            let current=phase();
            if duration==29_999 {
                assert_eq!(current.phase,RecordingReadbackPhase::RebuildingGameAudio);
                assert_eq!(current.sealed_replay_ms,Some(0));
                assert!(live.admit_at(30,Instant::now()).is_err());
                // Even a full live audio edge cannot escape the missing
                // current closed window; accepted PTS at the raw endpoint
                // prevents the existing +1ms close-witness adjustment.
                live.note_source_frame(Instant::now(),origin+30_100_000_000).unwrap();
                let mut state=live.state.lock().unwrap();
                state.fixture_audio=Some(Ok(ReplayAudioWindow {
                    generation:1,origin_ns:origin,start_ns:origin+100_000_000,end_ns:origin+30_100_000_000,
                }));
                drop(state);
                assert!(live.admit_at(30,Instant::now()).is_err());
            } else {
                assert!(matches!(current.phase,RecordingReadbackPhase::Healthy{..}));
                assert_eq!(current.sealed_replay_ms,Some(30_000));
                assert!(live.admit_at(30,Instant::now()).is_ok());
            }
            let wrong=RecordingScope { account:owner.account+1,..owner.clone() };
            assert!(manager.scope_capability_readback(&wrong).is_none());
            let wrong=RecordingScope { app_id:owner.app_id+1,..owner.clone() };
            assert!(manager.scope_capability_readback(&wrong).is_none());
            let wrong=RecordingScope { session:owner.session+1,..owner.clone() };
            assert!(manager.scope_capability_readback(&wrong).is_none());

            // This is a separate, explicitly video-only fixture, not a
            // downgrade of the existing owner/audio grant.
            let video_root=tempfile::tempdir().unwrap();
            let (video,video_owner,video_live,_)=w50_cover_setup(video_root.path(),Some(b"video-fixture"));
            assert!(matches!(video.scope_capability_readback(&video_owner).unwrap().phase,RecordingReadbackPhase::Healthy{..}));
            assert_eq!(video.scope_capability_readback(&video_owner).unwrap().sealed_replay_ms,Some(2_000));
            assert!(video_live.admit_at(30,Instant::now()).is_ok());
        }
    }

    #[test]
    fn w46_replay_short_tail_requires_every_actual_admitted_picture() {
        let l=ledger(Path::new("memory-only"));
        let now=Instant::now();
        for ms in [0,33,66,99,132] {
            l.note_source_frame(now+Duration::from_millis(ms),1_000_000+ms*1_000_000).unwrap();
        }
        let read=l.admit_at(30,now+Duration::from_millis(132)).unwrap();
        let coverage=read.coverage.as_ref().expect("real source PTS proof");
        assert_eq!((read.begin,read.end),(0,132));
        assert_eq!(&*coverage.pts_ms,&[0,33,66,99]);
        let frame=|ms:u64|format!("packet|pts_time={:.3}|duration_time=0.033000|flags=K__\n",ms as f64/1000.0);
        let report=|times:&[u64]|times.iter().map(|&ms|frame(ms)).collect::<String>()+"format|start_time=0.000000\n";
        let complete=replay_output_video_proof(&report(&[0,33,66,99]),132).unwrap();
        assert_eq!((complete.0.duration_ms,complete.1.len()),(132,4));
        assert!(replay_output_matches_source(&complete.1,coverage,1));
        let missing_tail=replay_output_video_proof(&report(&[0,33,66]),132).unwrap();
        assert_eq!(missing_tail.0.duration_ms,99); // old general tolerance alone was insufficient
        assert!(!replay_output_matches_source(&missing_tail.1,coverage,1));
        let compressed=replay_output_video_proof(&report(&[0,20,40,60]),132).unwrap();
        assert!(!replay_output_matches_source(&compressed.1,coverage,1));
        l.note_source_frame(now+Duration::from_millis(165),166_000_000).unwrap();
        assert_eq!(&*read.coverage.as_ref().unwrap().pts_ms,&[0,33,66,99]); // later frame cannot move the admitted cutoff
        l.stop_source();
        assert!(l.admit_at(30,now+Duration::from_millis(165)).is_err());
        let other=ledger(Path::new("different-memory-only"));
        other.note_source_frame(now,9_000_000_000).unwrap();
        assert!(other.admit_at(30,now).is_err(),"one new source PTS has no interval");
        other.note_source_frame(now+Duration::from_millis(33),9_033_000_000).unwrap();
        let next=other.admit_at(30,now+Duration::from_millis(33)).unwrap();
        assert_eq!(&*next.coverage.as_ref().unwrap().pts_ms,&[0]);
        assert_eq!((next.begin,next.end),(0,33));
        assert!(other.note_source_frame(now+Duration::from_millis(500),9_500_000_000).is_err());
        assert!(!other.healthy()); // pause/wake is not replay stitching
    }

    #[test]
    fn m51h_direct_save_cut_is_the_last_arrival_at_request_not_a_later_rollover() {
        let at=Instant::now();
        let source=ledger(Path::new("synthetic-m51h-no-media"));
        source_range(&source,at,0,320);
        {
            let mut state=source.state.lock().unwrap();
            for seq in 0..16 {
                state.closed.push_back(memory_segment(seq,seq*2000,(seq+1)*2000,at));
            }
            state.next_seq=16;
            state.last_end=Some(32000);
        }
        // The request obtained its Instant before the ledger lock; the
        // compositor and segment close can win the lock before the reader.
        let requested_at=at+Duration::from_millis(31950);
        let read=source.admit_at(30,requested_at).unwrap();
        assert_eq!((read.begin,read.end),(1900,31900));
        assert_eq!(read.coverage.as_ref().unwrap().pts_ms.last(),Some(&31800));
        assert!(read.coverage.as_ref().unwrap().pts_ms.iter().copied().eq((1900..31900).step_by(100)));
        assert_eq!(read.wait_closed().unwrap().last().unwrap().seq,15);
        // Receipt length cannot drift as newer frames become available.
        source_range(&source,at,321,322);
        assert_eq!(read.end-read.begin,30_000);
        assert_eq!(read.ticket.as_ref().unwrap().end,31900);
        let next=source.admit_at(30,at+Duration::from_millis(32200)).unwrap();
        assert_eq!((next.begin,next.end),(2200,32200));
    }

    #[test]
    fn m51h_cold_request_cannot_borrow_frames_from_after_its_edge() {
        let at=Instant::now();
        let source=ledger(Path::new("synthetic-m51h-cold"));
        source_range(&source,at,0,12);
        assert!(source.admit_at(30,at).is_err(),"before a positive cutoff, no video is available");
        assert!(source.admit_at(30,at+Duration::from_millis(50)).is_err(),"post-edge samples cannot prove a cold request");
        let request=source.admit_at(30,at+Duration::from_millis(450)).unwrap();
        assert_eq!((request.begin,request.end),(0,400));
        assert_eq!(&*request.coverage.as_ref().unwrap().pts_ms,&[0,100,200,300]);
        source.stop_source();
        assert!(source.admit_at(30,at+Duration::from_millis(1200)).is_err());
        assert_eq!(request.wait_closed().unwrap_err(),"Capture ended before requested replay interval sealed");
        // A different game's ring may reopen immediately with identical PTS
        // and sequence numbers. It cannot finish or extend this read.
        let successor=ledger(Path::new("synthetic-m51h-next"));
        source_range(&successor,at+Duration::from_secs(3),0,10);
        let next=successor.admit_at(30,at+Duration::from_millis(4000)).unwrap();
        assert_eq!((next.begin,next.end),(0,1000));
        assert!(!next.ticket.as_ref().unwrap().source.ptr_eq(&request.ticket.as_ref().unwrap().source));
        assert_eq!(request.wait_closed().unwrap_err(),"Capture ended before requested replay interval sealed");
    }

    #[test]
    fn m51h_source_clock_jump_and_same_frame_stop_remain_fail_closed() {
        let at=Instant::now();
        let source=ledger(Path::new("synthetic-m51h-clock"));
        source_range(&source,at,0,10);
        let old=source.admit_at(30,at+Duration::from_millis(1000)).unwrap();
        assert!(source.note_source_frame(at+Duration::from_millis(1100),3_000_000_000).is_err());
        assert_eq!(old.wait_closed().unwrap_err(),"Replay source PTS discontinuity");
        assert!(source.admit_at(30,at+Duration::from_millis(1100)).is_err());
        source.stop_source();
        assert!(source.admit_at(30,at+Duration::from_millis(1100)).is_err());
    }

    #[test]
    fn m51h_terminal_rejects_nonzero_but_truncated_receipt() {
        for (begin,end,measured,ok) in [
            (0,30_000,1,false),(0,30_000,29_000,false),
            (0,30_000,29_847,false),(0,30_000,29_848,true),
            (0,30_000,29_999,true),(0,30_000,30_001,false),
            (500,900,200,false),(500,900,250,true),(500,900,399,true),
        ] {
            assert_eq!(replay_receipt_duration_valid(begin,end,measured),ok);
            assert_eq!(replay_metadata_duration_valid(begin,end,measured,measured),ok);
        }
    }

    #[test]
    fn m51h_truncated_managed_completion_cannot_claim_success_or_consume_new_session() {
        let at=Instant::now();
        let source=ledger(Path::new("synthetic-old-no-media"));
        let next=ledger(Path::new("synthetic-new-no-media"));
        source_range(&source,at,0,20);
        source_range(&next,at,0,4);
        let owner=scope(7,91,1,"synthetic-output");
        let successor=scope(7,91,2,"synthetic-output");
        let old=source.admit_at(30,at+Duration::from_millis(2000)).unwrap();
        let short=next.admit_at(30,at+Duration::from_millis(400)).unwrap();
        let path=PathBuf::from("synthetic-replay.mp4");
        let mut state=AsyncSaveStatus {in_flight:2,..Default::default()};
        for (id,owner,read) in [(11,&owner,&old),(12,&successor,&short)] {
            let permit=PublicationPermit::new().for_managed_save();
            assert_eq!(permit.publish(||Ok(())),Ok(())); // claim only; no files.
            state.scoped_pending.insert(id,owner.clone());
            state.replay_reads.insert(id,read.ticket.as_ref().unwrap().clone());
            state.save_permits.insert(id,permit);
        }
        let shared=Mutex::new(state);
        let arrive=|id,claim:&RecordingScope,ms| record_scoped_save_receipt(&shared,id,
            Some(claim.app_id),Some(path.clone()),Some(claim.clone()),Ok(Some(path.clone())),Some(ms),None);
        arrive(11,&successor,400);
        assert_eq!(shared.lock().unwrap().in_flight,2);
        arrive(11,&owner,1);
        arrive(11,&owner,2000);
        {
            let state=shared.lock().unwrap();
            let failed=&state.completed[&11];
            assert!(failed.result.is_err() && failed.duration_ms.is_none());
            assert!(state.last_completed_clip.is_none());
            assert_eq!(state.scoped_pending.get(&12),Some(&successor));
            assert_eq!(state.in_flight,1);
        }
        arrive(12,&successor,399);
        let state=shared.lock().unwrap();
        assert_eq!(state.completed[&12].result,Ok(path));
        assert_eq!(state.completed[&12].duration_ms,Some(399));
        assert_eq!(state.pending_delivery.len(),2);
        assert_eq!(state.in_flight,0);
    }


    #[test]
    fn w52_replay_press_cut_uses_real_prepress_pts_despite_800ms_latency() {
        let t = Instant::now();
        let source = Arc::new(ReplayLedger::new(PathBuf::from("synthetic-ring"), PREFIX.into()));
        for i in 0..=16u64 {
            source.note_source_frame(t + Duration::from_millis(i * 100),
                1_000_000_000 + i * 100_000_000).unwrap();
        }
        let press = t + Duration::from_millis(800);
        let now = t + Duration::from_millis(1600);
        let read = source.admit_press(30, now, press).unwrap();
        assert_eq!((read.begin, read.end), (0, 800));
        assert_eq!(&*read.coverage.as_ref().unwrap().pts_ms, &[0,100,200,300,400,500,600,700]);
        // Later current source observations cannot extend the original grant.
        source.note_source_frame(t + Duration::from_millis(1700), 2_700_000_000).unwrap();
        assert_eq!(read.end, 800);
        assert!(source.admit_press(30, t + Duration::from_millis(1700),
            t + Duration::from_millis(699)).is_err()); // 1001ms stale
        assert!(source.admit_press(30, t + Duration::from_millis(1900),
            t + Duration::from_millis(1500)).is_err()); // producer stale
        assert!(source.admit_press(30, now, now + Duration::from_millis(1)).is_err());
        let later = Arc::new(ReplayLedger::new(PathBuf::from("synthetic-next-ring"), PREFIX.into()));
        for i in 0..=8u64 {
            later.note_source_frame(t + Duration::from_millis(900+i*100),
                2_000_000_000+i*100_000_000).unwrap();
        }
        assert!(later.admit_press(30, t + Duration::from_millis(1700), press).is_err());
        source.state.lock().unwrap().source_arrivals.clear();
        assert!(source.admit_press(30, t + Duration::from_millis(1700), press).is_err());
    }

    #[test]
    fn w52_replay_inventory_only_reuses_current_source_version_and_software() {
        use std::cell::Cell;
        let stamp=TrimSourceStamp {
            len: 17, modified: UNIX_EPOCH,
            #[cfg(unix)]
            unix: (1, 2, 3, 4),
        };
        let key=ReplayEncoderKey { executable: PathBuf::from("synthetic-ffmpeg"), stamp,
            version: "version a".into() };
        let mut changed=key.clone();
        changed.version="version b".into();
        let ring=ReplayLedger::new(PathBuf::from("synthetic-ring"),PREFIX.into());
        let source=&ring.software_inventory;
        let next_ring=ReplayLedger::new(PathBuf::from("synthetic-ring"),PREFIX.into());
        let next_source=&next_ring.software_inventory;
        assert!(!Arc::ptr_eq(source,next_source));
        let calls=Cell::new(0);
        let probe=|| {calls.set(calls.get()+1);Some(VideoEncoder::X264)};
        assert_eq!(source.select(Some(&key), &||true, probe),Some(VideoEncoder::X264));
        assert_eq!(source.select(Some(&key), &||true, ||panic!("duplicate inventory")),Some(VideoEncoder::X264));
        assert_eq!(calls.get(),1);
        assert_eq!(source.select(Some(&changed), &||true, probe),Some(VideoEncoder::X264));
        assert_eq!(next_source.select(Some(&changed), &||true, probe),Some(VideoEncoder::X264));
        assert_eq!(calls.get(),3);
        assert_eq!(source.select(Some(&changed), &||false, ||panic!("revoked inventory")),None);
        source.invalidate(Some(&changed));
        assert_eq!(source.select(Some(&changed), &||true, ||Some(VideoEncoder::V4l2)),None);
        assert_eq!(source.select(Some(&changed), &||true, probe),Some(VideoEncoder::X264));
        assert_eq!(calls.get(),4);
        let mut replaced=changed.clone();
        replaced.stamp.len+=1;
        assert_eq!(source.select(Some(&replaced), &||true, probe),Some(VideoEncoder::X264));
        assert_eq!(source.select(None, &||true, probe),Some(VideoEncoder::X264));
        assert_eq!(source.select(None, &||true, probe),Some(VideoEncoder::X264));
        assert_eq!(calls.get(),7);
        // A query that finishes after cancellation cannot populate the cell.
        let active=Cell::new(true);
        let cancelled_source=ReplaySoftwareInventory::default();
        assert_eq!(cancelled_source.select(Some(&key), &||active.get(), || {
            active.set(false);Some(VideoEncoder::X264)
        }),None);
        assert_eq!(cancelled_source.select(Some(&key), &||true, probe),Some(VideoEncoder::X264));
        assert_eq!(calls.get(),8);
    }

    #[test]
    fn w52_thirty_second_replay_rejects_interior_pts_skew_with_same_count_and_edges() {
        // Emulate real monotonic completed frames on both sides of a segment
        // seam. The final sample at 30s is the excluded half-open edge.
        let ledger=ledger(Path::new("memory-only"));
        let now=Instant::now();
        for ms in (0..=30_000).step_by(25) {
            ledger.note_source_frame(now,1_000_000+ms*1_000_000).unwrap();
        }
        let source=replay_source_coverage(&ledger.state.lock().unwrap(),0,30_000).unwrap();
        let report=|skew:i64| {
            let mut lines=String::new();
            for (i,ms) in source.pts_ms.iter().enumerate() {
                let us=20_000+(*ms as i64)*1000+if i==480{skew}else{0};
                let flags=if i==0{"K__"}else{"___"};
                lines.push_str(&format!("packet|pts_time={}.{:06}|duration_time=0.025000|flags={flags}\n",
                    us/1_000_000,us%1_000_000));
            }
            lines+"format|start_time=0.000000\n"
        };
        let (good,pts)=replay_output_video_proof(&report(2_000),30_000).unwrap();
        assert_eq!(pts.len(),1200);
        assert!(replay_output_matches_source(&pts,&source,15));
        let (skew,bad)=replay_output_video_proof(&report(10_000),30_000).unwrap();
        // Old witnesses (count, duration, and both edge PTS) all agree.
        assert_eq!((good.first_us,good.last_pts_us,good.duration_ms,pts.len()),
                   (skew.first_us,skew.last_pts_us,skew.duration_ms,bad.len()));
        // Audio's continuous 48kHz sample clock alone cannot detect this
        // middle-of-window picture skew. Both independent proofs are needed.
        use serde_json::json;
        let packets:Vec<_>=(0..1_440_000).step_by(1024).map(|start|{
            json!({"stream_index":1,"pts":960+start,"duration":(1_440_000-start).min(1024),"flags":"K__"})
        }).collect();
        let audio=json!({"streams":[{"index":1,"codec_name":"aac","sample_rate":"48000",
            "channels":2,"time_base":"1/48000"}],"packets":packets}).to_string();
        assert!(replay_aac_coverage(&audio,good).is_some());
        assert!(replay_aac_coverage(&audio,skew).is_some());
        assert!(!replay_output_matches_source(&bad,&source,15));
    }

    #[test]
    fn m44j_manual_terminal_requires_measured_source_and_replay_interval() {
        let source = ManualCaptureReceipt { frames: Some(3), audio: true };
        let frames = [0_u8; 3];
        assert_eq!(source.checked_source_decode(Some((67, frames[..2].len() as u64))), Err(MANUAL_SOURCE_SHORT));
        assert_eq!(source.checked_source_decode(Some((100, frames.len() as u64))), Ok((100, 3)));
        assert_ne!(source.checked_source_decode(None), Err(MANUAL_SOURCE_SHORT));
        assert_ne!(source.checked_source_decode(Some((0, 0))), Err(MANUAL_SOURCE_SHORT));
        assert_ne!(source.checked_source_decode(Some((134, 4))), Err(MANUAL_SOURCE_SHORT));
        let no_track = r#"{"streams":[]}"#;
        let one_track = r#"{"streams":[{"codec_name":"aac","channels":2,"sample_rate":"48000"}]}"#;
        let two_tracks = r#"{"streams":[{"codec_name":"aac"},{"codec_name":"aac"}]}"#;
        assert_eq!(source.checked_source_audio(observe_game_audio_layout(no_track)), Err(MANUAL_TRACK_MISMATCH));
        assert_eq!(source.checked_source_audio(observe_game_audio_layout(two_tracks)), Err(MANUAL_TRACK_MISMATCH));
        assert_eq!(source.checked_source_audio(observe_game_audio_layout(one_track)), Ok(true));
        let silent = ManualCaptureReceipt { audio: false, ..source };
        assert_eq!(silent.checked_source_audio(observe_game_audio_layout(one_track)), Err(MANUAL_TRACK_MISMATCH));
        assert_eq!(silent.checked_source_audio(observe_game_audio_layout(no_track)), Ok(false));
        for unknown in [r#"{"streams":[{}]}"#, "private/fixture", r#"{"streams":[{"codec_name":"opus"}]}"#] {
            assert_eq!(source.checked_source_audio(observe_game_audio_layout(unknown)), Err("Recording audio layout could not be verified"));
        }
        assert!(replay_metadata_duration_valid(0,30_000,29_999,30_000));
        assert!(!replay_metadata_duration_valid(0,30_000,29_200,30_000));
    }

    #[test]
    fn w52_ring_duration_requires_final_sample_without_reordering_output() {
        assert!(REPLAY_MP4_VIDEO_ARGS.windows(2).any(|p| p == ["-bf","0"]));
        assert!(REPLAY_MP4_VIDEO_ARGS.windows(2).any(|p| p == ["-fps_mode","vfr"]));
        assert!(REPLAY_MP4_VIDEO_ARGS.windows(2).any(|p| p == ["-enc_time_base","1:1000"]));
        let reordered = concat!(
            "packet|pts_time=0.000000|duration_time=N/A|flags=K__\n",
            "packet|pts_time=0.100000|duration_time=N/A|flags=___\n",
            "packet|pts_time=0.033000|duration_time=N/A|flags=___\n",
            "packet|pts_time=0.066000|duration_time=N/A|flags=___\n",
            "format|start_time=0.000000\n",
        );
        // FFmpeg 7.1.1: all four pictures decode, but VFR x264 with its
        // default B frames leaves no terminal packet-duration witness.
        assert!(replay_output_video_timeline(reordered,132,4).is_none());
        let playable = concat!(
            "packet|pts_time=0.000000|duration_time=0.033000|flags=K__\n",
            "packet|pts_time=0.033000|duration_time=0.033000|flags=___\n",
            "packet|pts_time=0.066000|duration_time=0.034000|flags=___\n",
            "packet|pts_time=0.100000|duration_time=0.033000|flags=___\n",
            "format|start_time=0.000000\n",
        );
        let (video,pts)=replay_output_video_timeline(playable,132,4).unwrap();
        let source=ReplaySourceCoverage{pts_ms:Box::new([0,33,66,100])};
        assert_eq!((video.duration_ms,video.end_us),(133,133_000));
        assert!(replay_output_matches_source(&pts,&source,1));
        assert!(replay_output_tail_matches_source(video,&source,0,132));
        assert!(replay_output_video_timeline(playable,132,3).is_none());
        assert!(replay_output_video_timeline(&playable.replacen("flags=K__","flags=___",1),132,4).is_none());
        let too_long=playable.replace("pts_time=0.100000|duration_time=0.033000","pts_time=0.100000|duration_time=0.251000");
        assert!(replay_output_video_timeline(&too_long,132,4).is_none());
    }

    #[test]
    fn w52_replay_exact_end_rejects_same_pts_padded_or_truncated_final_hold() {
        // The final source frame at 132ms is the excluded half-open cut,
        // including a short first save and the exact keyframe boundary.
        let source=ReplaySourceCoverage {pts_ms:Box::new([0,33,66,99])};
        let report=|tail:&str| format!(
            "packet|pts_time=0.000000|duration_time=0.033000|flags=K__\npacket|pts_time=0.033000|duration_time=0.033000|flags=___\npacket|pts_time=0.066000|duration_time=0.033000|flags=___\npacket|pts_time=0.099000|duration_time={tail}|flags=___\nformat|start_time=0.000000\n");
        for (tail, expected) in [("0.033000",true), ("0.034000",true),
            ("0.100000",false),("0.010000",false)] {
            let (video,pts)=replay_output_video_proof(&report(tail),132).unwrap();
            // The old PTS/count match alone accepts every variant.
            assert!(replay_output_matches_source(&pts,&source,1));
            assert_eq!(replay_output_tail_matches_source(video,&source,0,132),expected);
        }
        // Source-relative last presentation at a full 30s request, with a
        // 20ms shared mux-origin offset and exact source cadence.
        let source=ReplaySourceCoverage {pts_ms: (0..30_000u64).step_by(25)
            .collect::<Vec<_>>().into_boxed_slice()};
        let video=ReplayVideoCoverage {first_us:20_000,last_pts_us:29_995_000,
            end_us:30_020_000,duration_ms:30_000};
        assert!(replay_output_tail_matches_source(video,&source,0,30_000));
        assert!(!replay_output_tail_matches_source(ReplayVideoCoverage {
            end_us:30_021_000,duration_ms:30_001,..video
        },&source,0,30_000));
        assert!(!replay_output_tail_matches_source(ReplayVideoCoverage {
            end_us:30_100_000,duration_ms:30_080,..video
        },&source,0,30_000));
        assert!(!replay_output_tail_matches_source(video,&source,0,29_000));
        assert!(!replay_receipt_duration_valid(0,30_000,30_001));
        assert!(!replay_receipt_duration_valid(20,20,1));
        assert!(replay_metadata_duration_valid(0,132,133,132));
        assert!(replay_metadata_duration_valid(0,30_000,29_999,30_000));
        assert!(!replay_metadata_duration_valid(0,30_000,29_999,30_001));
        assert!(!replay_metadata_duration_valid(0,30_000,29_999,29_900));
    }

    #[test]
    fn w46_mode_switch_waits_for_same_replay_terminal_but_off_revokes() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("cfg.json");
        let mut config=RecordingConfig::default();config.mode=RecordingMode::Background;
        save_config_to(&path,&config).unwrap();
        let mut mgr=RecordingManager::new_for_test(path.clone(),dir.path().join("recordings"),BackendCaps::default());
        let owner=scope(2,3,4,"synthetic");mgr.observe_running_scope(Some(owner.clone()));
        let l=ledger(dir.path());let now=Instant::now();
        source_range(&l,now,0,20);closed(&l,0,0,2000);
        let read=l.admit_at(30,now+Duration::from_millis(2000)).unwrap();
        let permit=PublicationPermit::new();
        {
            let mut status=mgr.async_save.lock().unwrap();
            status.in_flight=1;status.scoped_pending.insert(91,owner.clone());
            status.save_permits.insert(91,permit.clone());
            status.replay_reads.insert(91,read.ticket.clone().unwrap());
        }
        let mut next=config.clone();next.mode=RecordingMode::Manual;
        mgr.observe_running_scope(Some(owner.clone()));
        let blocked=mgr.update_config(next.clone()).unwrap_err();
        assert_eq!(blocked.kind(),io::ErrorKind::WouldBlock);
        assert_eq!(mgr.config(),&config);
        assert_eq!(load_config_from(&path),config);
        assert!(permit.valid() && mgr.save_receipt(&owner,91).is_none());
        mgr.observe_running_scope(Some(owner.clone()));
        assert_eq!(mgr.authorize_scope(&owner).err(),Some("Replay save is busy"));
        assert!(mgr.capture_scope.is_none());
        record_scoped_save_receipt(&mgr.async_save,91,Some(owner.app_id),None,Some(owner.clone()),
            Err("synthetic publication failure"),None,None);
        assert!(mgr.save_receipt(&owner,91).unwrap().result.is_err());
        mgr.update_config(next.clone()).unwrap();
        assert_eq!(load_config_from(&path),next);
        assert!(!mgr.background_capture_requested());
        let hard=PublicationPermit::new();
        {
            let mut status=mgr.async_save.lock().unwrap();
            status.in_flight=1;status.scoped_pending.insert(92,owner.clone());
            status.save_permits.insert(92,hard.clone());
        }
        next.mode=RecordingMode::Off;
        mgr.update_config(next.clone()).unwrap();
        assert_eq!(load_config_from(&path),next);
        assert!(!hard.valid(),"Off always revokes pending publication");
        assert!(mgr.capture_scope.is_none());
    }

    #[test]
    fn m49r_properties_mode_choice_never_uses_another_games_live_scope() {
        use crate::bigpicture::{
            GameRecordingPolicy as Policy,
            settings::{
                property_input::recording_preference_readout,
                recording_property_input::{
                    RecordingPropertyPickerWitness, recording_property_presentation_scope,
                },
            },
        };
        use RecordingMode::{Background, Manual};

        let capture = scope(2, 31, 7, "synthetic");
        let game = scope(2, 32, 7, "synthetic");
        let launch = |scope: &RecordingScope| Some((scope.account, scope.app_id, scope.session));
        let master = Background;
        let config = RecordingConfig {
            mode: master,
            ..RecordingConfig::default()
        };
        let mut manager =
            RecordingManager::in_memory_for_test(config.clone(), BackendCaps::default());
        let active = RecordingState::Recording {
            started_unix_secs: 1,
            app_id: Some(capture.app_id),
        };
        manager.capture_scope = Some(capture.clone());
        manager.state = active.clone();
        // A is still playing and owns a save, while Properties is showing B.
        // Do not launch any worker, probe any service, or create a media file.
        let permit = PublicationPermit::new();
        {
            let mut saves = manager.async_save.lock().unwrap();
            saves.scoped_pending.insert(3, capture.clone());
            saves.save_permits.insert(3, permit.clone());
        }

        let opener = |id: u32, visit: u64| egui::Id::new(("fixture", capture.account, id, visit));
        let choice = |opener, policy| {
            let readout = recording_preference_readout(master, Ok(policy));
            let shown = recording_property_presentation_scope(opener, "en", "english")
                .with(readout.selected.unwrap());
            (readout.effective, shown)
        };
        let a = opener(capture.app_id, 1);
        let b = opener(game.app_id, 2);
        let (inherited, a_default) = choice(a, Policy::Inherit);
        let (explicit, a_custom) = choice(a, Policy::RequestBackground);
        assert_eq!(inherited, explicit);
        assert_ne!(a_default, a_custom, "same effective mode is not the same choice");

        let old = RecordingPropertyPickerWitness::new(a, a_default);
        assert!(old.is_current(Some(a), Some(a_default)));
        // Close A's chooser, visit B, then return to A. The saved preference is
        // still Inherit in the fixture; A's old waiter must not own either view.
        for new_opener in [b, opener(capture.app_id, 3)] {
            let (_, readback) = choice(new_opener, Policy::Inherit);
            assert!(!old.owns_opener(Some(new_opener)));
            assert!(!old.is_current(Some(new_opener), Some(readback)));
        }

        for requested in [Policy::Inherit, Policy::RequestBackground, Policy::RequestManual] {
            let (next, _) = choice(b, requested);
            manager.observed = Some((capture.clone(), Instant::now()));
            assert_eq!(manager.preflight_non_off_mode_change(master, next, launch(&game)), Ok(()));
            assert_eq!(manager.capture_scope.as_ref(), Some(&capture));
            assert_eq!(manager.state, active);
            assert!(permit.valid());
            assert!(manager.async_save.lock().unwrap().scope_has_pending_save(&capture));
        }
        // Positive control: the same busy state actually protects A, including
        // a policy change whose effective Background mode would not change.
        for next in [Background, Manual] {
            manager.observed = Some((capture.clone(), Instant::now()));
            assert_eq!(
                manager.preflight_non_off_mode_change(master, next, launch(&capture)),
                Err("Replay save is busy")
            );
        }
        assert_eq!(manager.config(), &config);
    }


    #[cfg(target_os="linux")]
    #[test]
    fn w52_non_off_switch_preserves_unresolved_manual_ticket_and_pending_save() {
        // Only temporary synthetic source metadata; the mock close completes
        // without a real encoder, capture, tool probe or publication.
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("cfg.json");
        let mut config = RecordingConfig::default();
        config.mode = RecordingMode::Manual;
        save_config_to(&path, &config).unwrap();
        let mut mgr = RecordingManager::new_for_test(path.clone(),
            root.path().join("recordings"), BackendCaps::default());
        let owner = scope(2, 3, 4, "synthetic");
        let launch = Some((owner.account, owner.app_id, owner.session));
        let foreign = Some((owner.account, owner.app_id, owner.session + 1));
        let make_tail = |mgr: &mut RecordingManager, ticket, expires| {
            let directory = Arc::new(tempfile::tempdir_in(root.path()).unwrap());
            let staging = directory.path().join("unpublished.synthetic");
            std::fs::write(&staging, b"synthetic not media").unwrap();
            let output = root.path().join("never-published.synthetic");
            mgr.observed = None;
            mgr.covered = Some(CoveredRecordingScope {
                scope: owner.clone(), expires, background_replay: false,
            });
            mgr.sealed_manual = Some(SealedManual {
                scope: owner.clone(), ticket, expires, directory: directory.clone(),
                staging: staging.clone(), output, max_bytes: 4096, remaining: 4096,
                closed: std::thread::spawn(|| Err("synthetic close only")),
            });
            (Arc::downgrade(&directory), staging)
        };
        let (private, staging) = make_tail(&mut mgr, 93, Instant::now() + Duration::from_secs(20));
        let permit = PublicationPermit::new();
        mgr.async_save.lock().unwrap().save_permits.insert(94, permit.clone());
        let mut next = config.clone();
        next.mode = RecordingMode::Background;
        let blocked = mgr.update_config(next.clone()).unwrap_err();
        assert_eq!(blocked.kind(), io::ErrorKind::WouldBlock);
        let reason = "Manual recording stopped. Save or discard this recording.";
        // Same exact preflight is also invoked by per-game preference commits.
        assert_eq!(mgr.preflight_non_off_mode_change(config.mode, next.mode, launch), Err(reason));
        assert_eq!(mgr.preflight_non_off_mode_change(config.mode, config.mode, launch), Err(reason));
        assert!(mgr.preflight_non_off_mode_change(config.mode, next.mode, foreign).is_ok());
        assert!(mgr.preflight_non_off_mode_change(config.mode, RecordingMode::Off, launch).is_ok());
        assert_eq!(mgr.config(), &config);
        assert_eq!(load_config_from(&path), config);
        assert_eq!(mgr.sealed_manual_ticket(&owner), Some(93));
        assert_eq!(std::fs::read(&staging).unwrap().as_slice(), b"synthetic not media");
        assert!(private.upgrade().is_some() && permit.valid());
        assert!(mgr.async_save.lock().unwrap().scoped_pending.is_empty());
        // A wrong/old discard confirmation does not release ownership.
        assert!(!mgr.discard_sealed_manual(&owner, 92));
        assert!(mgr.update_config(next.clone()).is_err());
        assert!(mgr.discard_sealed_manual(&owner, 93));
        assert!(private.upgrade().is_none());
        assert!(mgr.sealed_manual_ticket(&owner).is_none());
        assert!(mgr.preflight_non_off_mode_change(config.mode, next.mode, launch).is_ok());

        // Simulate the already admitted manual save, never actual export.
        mgr.state = RecordingState::Saving;
        let saving_permit = PublicationPermit::new();
        {
            let mut status = mgr.async_save.lock().unwrap();
            status.in_flight = 1;
            status.scoped_pending.insert(95, owner.clone());
            status.save_permits.insert(95, saving_permit.clone());
        }
        assert_eq!(mgr.update_config(next.clone()).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(mgr.preflight_non_off_mode_change(config.mode, next.mode, launch),
            Err("Wait for the manual recording to finish saving"));
        assert_eq!(load_config_from(&path), config);
        assert!(saving_permit.valid() && permit.valid());
        record_scoped_save_receipt(&mgr.async_save, 95, Some(owner.app_id), None,
            Some(owner.clone()), Err("synthetic terminal"), None, None);
        assert!(mgr.save_receipt(&owner, 95).unwrap().result.is_err());
        mgr.update_config(next.clone()).unwrap();
        assert_eq!(mgr.config(), &next);
        assert_eq!(load_config_from(&path), next);
        assert!(!mgr.background_capture_requested() && mgr.capture_scope.is_none());
        assert!(!permit.valid());
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w52_manual_mode_ownership_does_not_block_expiry_or_scope_loss() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("cfg.json");
        let mut config = RecordingConfig::default();
        config.mode = RecordingMode::Manual;
        save_config_to(&path, &config).unwrap();
        let owner = scope(2, 3, 4, "synthetic");
        let next = RecordingConfig { mode: RecordingMode::Background, ..config.clone() };
        let off = RecordingConfig { mode: RecordingMode::Off, ..config.clone() };
        for boundary in 0..4 {
            save_config_to(&path, &config).unwrap();
            let mut mgr = RecordingManager::new_for_test(path.clone(),
                root.path().join("recordings"), BackendCaps::default());
            let directory = Arc::new(tempfile::tempdir_in(root.path()).unwrap());
            let private = Arc::downgrade(&directory);
            let expires = if boundary == 0 { Instant::now() - Duration::from_millis(1) }
                else { Instant::now() + Duration::from_secs(20) };
            mgr.covered = Some(CoveredRecordingScope {
                scope: owner.clone(), expires, background_replay: false,
            });
            mgr.sealed_manual = Some(SealedManual {
                scope: owner.clone(), ticket: 96, expires,
                staging: directory.path().join("fixture-only"),
                output: root.path().join("never-published"), directory,
                max_bytes: 4096, remaining: 4096,
                closed: std::thread::spawn(|| Err("synthetic close only")),
            });
            let permit = PublicationPermit::new();
            mgr.async_save.lock().unwrap().save_permits.insert(97, permit.clone());
            match boundary {
                1 => mgr.observe_running_scope(None),
                2 => mgr.observe_running_scope(Some(scope(2, 3, 5, "synthetic"))),
                _ => {}
            }
            let wanted = if boundary == 3 { &off } else { &next };
            mgr.update_config(wanted.clone()).unwrap();
            assert!(mgr.sealed_manual.is_none() && private.upgrade().is_none());
            assert!(!permit.valid(), "hard boundary revokes even an unresolved source's old lease");
            assert_eq!(load_config_from(&path), *wanted);
            assert!(!mgr.background_capture_requested() && mgr.capture_scope.is_none());
        }
    }

    #[cfg(target_os="linux")]
    #[test]
    fn m27u_manual_tail_fence_never_keeps_live_admission_or_survives_revocation(){
        let scope=RecordingScope{account:1,app_id:2,session:3,output:"synthetic".into()};
        let grant=CaptureGrant::new(scope.clone(),Instant::now());
        let wrong=RecordingScope{session:4,..scope.clone()};
        assert!(!grant.fence_manual_stop(&wrong));
        assert!(grant.valid()&&grant.manual_pcm.live());
        assert!(grant.fence_manual_stop(&scope));
        assert!(!grant.valid()&&!grant.manual_pcm.live());
        assert_eq!(grant.clock.1.load(Ordering::Acquire),0);
        assert!(grant.manual_pcm.tail_current());
        assert!(grant.submit_if_current::<()>(||panic!("new capture after fence")).is_err());
        assert!(!grant.fence_manual_stop(&scope)); // no deadline refresh
        let permit=PublicationPermit::new().for_manual_pcm_tail(Some(grant.manual_pcm.clone()));
        permit.revoke();
        assert!(!grant.manual_pcm.tail_current());
        let cover=CaptureGrant::new(scope.clone(),Instant::now());
        assert!(cover.fence_ordinary_cover());
        assert!(!cover.manual_pcm.tail_current()&&!cover.manual_pcm.live());
        let expired=CaptureGrant::new(scope.clone(),Instant::now()-Duration::from_millis(CAPTURE_LEASE_MS+1));
        assert!(!expired.fence_manual_stop(&scope)&&!expired.manual_pcm.tail_current());
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w46_direct_manual_stop_fences_only_the_current_manual_packet() {
        let owner=scope(2,3,4,"synthetic");
        let grant=CaptureGrant::new(owner.clone(),Instant::now());
        let foreign=scope(2,3,5,"synthetic");
        assert!(!grant.fence_manual_stop(&foreign));
        assert!(grant.valid());
        // Only the already accepted private in-memory packet may drain.
        assert_eq!(grant.submit_if_current(||Ok(1)).unwrap(),1);
        assert!(grant.fence_manual_stop(&owner));
        assert!(grant.ordinary_cover.load(Ordering::Acquire));
        assert!(!grant.valid());
        assert!(grant.submit_if_current::<()>(||panic!("new video/PCM packet after manual stop")).is_err());
        assert!(!grant.renew(Instant::now()));
        let replay=CaptureGrant::new(owner.clone(),Instant::now());
        let l=ledger(Path::new("memory-only"));
        replay.bind_replay_source(&l).unwrap();
        assert!(!replay.fence_manual_stop(&owner));
        replay.revoke();
        assert!(!replay.ordinary_cover.load(Ordering::Acquire));
        assert!(l.state.lock().unwrap().source_stopped);
        let old=CaptureGrant::new(owner.clone(),Instant::now()-Duration::from_secs(1));
        assert!(!old.fence_manual_stop(&owner));
        assert!(!old.ordinary_cover.load(Ordering::Acquire));
    }

    #[test]
    fn ui_w13_source_timeline_uses_pts_and_caps_window() {
        let dir = tempfile::tempdir().unwrap();
        let l = ledger(dir.path());
        // Keep receipt time fixed: only the native PTS advances. Feed close
        // rows through the real ledger once the source covers each boundary.
        let now = Instant::now();
        for i in 0..=320 {
            l.note_source_frame(now, 1_000_000 + i * 100_000_000).unwrap();
            if i == 21 {
                assert_eq!(l.admit_at(7, now).err(), Some("Replay has not closed a segment"));
                closed(&l, 0, 0, 2_000);
            } else if i >= 40 && i % 20 == 0 {
                let end = i * 100;
                closed(&l, i / 20 - 1, end - 2_000, end);
            }
        }
        assert_eq!(l.admit_at(0, now).err(), Some("Empty replay interval"));
        let seven = l.admit_at(7, now).unwrap();
        assert_eq!((seven.begin, seven.end), (25_000, 32_000));
        assert_eq!(
            seven.wait_closed().unwrap().iter().map(|s| s.seq).collect::<Vec<_>>(),
            [12, 13, 14, 15]
        );
        let thirty = l.admit_at(60, now).unwrap();
        assert_eq!((thirty.begin, thirty.end), (2_000, 32_000));
        assert_eq!(
            thirty.wait_closed().unwrap().iter().map(|s| s.seq).collect::<Vec<_>>(),
            (1..16).collect::<Vec<_>>()
        );
        assert!(l.note_source_frame(now, 40_000_000_000).is_err());
        assert!(!l.healthy());
    }
    #[test]
    fn m43c_confirmed_return_freezes_earlier_duration_and_scope() {
        let target=scope(2,3,4,"DSI-1");
        let mut review=ReviewedRetention::new(target.clone(),None,30);
        review.set_title(2,9,Some(5),30);review.set_title(9,3,Some(5),30);
        assert_eq!(review.ceiling,30);
        review.set_title(2,3,Some(15),30);
        review.set_title(2,3,Some(90),30);
        assert_eq!(review.ceiling,15,"not even before the confirmed surface returns");
        review.set_title(2,3,None,30);review.tighten(10);review.tighten(45);
        assert_eq!(review.ceiling,10);
        assert_eq!(review.scope,target);
        assert_ne!(review.scope,scope(2,3,5,"DSI-1"));
        assert_ne!(review.scope,scope(2,3,4,"DSI-2"));
        assert_eq!(ReviewedRetention::new(target,Some(90),30).ceiling,90);
    }
    #[test]
    fn m43c_live_game_retention_tightens_same_grant_and_cannot_renew_budget() {
        let make=|minutes| {
            let mut grant=CaptureGrant::new(scope(2,3,4,"DSI-1"),Instant::now());
            grant.mode=Some(RecordingMode::Background);
            grant.retention_override=minutes;
            grant.limit_segments(grant.retention_limit(30));
            grant.set_budget(800);
            grant
        };
        let mut grant=make(None);
        let worker=grant.clone();
        let limits=|| *worker.ring_limits.lock().unwrap();
        assert_eq!(limits(),(901,800));
        for (owner,id,master) in [(8,3,RecordingMode::Background),(2,9,RecordingMode::Background),(2,3,RecordingMode::Off)] {
            grant.restrict_title_retention(owner,id,master,30,Some(5));
            assert_eq!(limits(),(901,800));
        }
        grant.restrict_title_retention(2,3,RecordingMode::Background,30,Some(15));
        assert_eq!(limits(),(451,800));
        worker.set_budget(710);
        grant.restrict_title_retention(2,3,RecordingMode::Background,30,Some(90));
        worker.limit_segments(2701); worker.set_budget(9000);
        assert_eq!(limits(),(451,710), "late worker and lengthening cannot replenish this grant");
        grant.restrict_title_retention(2,3,RecordingMode::Background,30,None);
        assert_eq!(limits(),(451,710), "reset only raises the next scope's effective value");
        assert_eq!(*make(Some(90)).ring_limits.lock().unwrap(),(2701,800));
        assert_eq!(*make(None).ring_limits.lock().unwrap(),(901,800));
        let mut manual=make(None); manual.mode=Some(RecordingMode::Manual);
        manual.restrict_title_retention(2,3,RecordingMode::Background,30,Some(5));
        assert_eq!(*manual.ring_limits.lock().unwrap(),(901,800));
    }
    #[test]
    fn ui_w15_grant_can_only_tighten_even_for_a_late_worker(){
        let g=CaptureGrant::new(scope(2,3,4,"DSI-1"),Instant::now());
        let late=g.clone();g.set_budget(700);g.limit_segments(15);
        late.set_budget(3000);late.limit_segments(65);
        assert_eq!(*late.ring_limits.lock().unwrap(),(15,700));
        g.set_budget(70);late.set_budget(9000);
        assert_eq!(g.budget(),70);assert_eq!(late.budget(),70);
        let expired=PublicationPermit::through(Some(Instant::now()-Duration::from_millis(1)));
        assert!(!expired.valid());assert!(expired.publish::<()>(||panic!("expired")).is_err());
    }
    #[test]
    fn ui_w15_only_closed_media_counts_zero_seven_thirty(){
        let directory=tempfile::tempdir().unwrap();let l=ledger(directory.path());
        let now=Instant::now();
        assert!(l.seal_closed_prefix().is_err());
        for i in 0..=350 {
            l.note_source_frame(now,1_000_000+i*100_000_000).unwrap();
            if i>0 && i%10==0 {closed(&l,i/10-1,(i/10-1)*1000,i*100);}
            if i==70 || i==350 {
                let pin=l.seal_closed_prefix().unwrap();
                assert_eq!(pin.end-pin.begin,(i*100).min(30000));
            }
        }
    }
    #[cfg(target_os="linux")]
    fn cover_fixture(mgr:&mut RecordingManager,scope:&RecordingScope,root:&Path,data:&[u8])->u64{
        fs::create_dir_all(root).unwrap();
        mgr.observe_running_scope(Some(scope.clone()));
        mgr.authorize_scope(scope).unwrap();
        let work=Arc::new(tempfile::Builder::new().prefix(".capture-").tempdir_in(root).unwrap());
        let path=work.path().join("capture.mkv");fs::write(&path,data).unwrap();
        mgr.active_staging=Some(path);mgr.active_output=Some(root.join("aurora_clip_3_test.mp4"));
        mgr.capture_dir=Some(work);*mgr.child.lock().unwrap()=Some(Capture::FrozenFixture);
        mgr.state=RecordingState::Recording{started_unix_secs:1,app_id:Some(scope.app_id)};
        let ticket=mgr.seal_manual_for_cover(scope).unwrap();mgr.observe_covered_scope(scope);
        assert!(mgr.active_scope().is_none());assert!(mgr.running_scope().is_none());
        assert!(mgr.covered_replay_scope().is_none());ticket
    }
    #[cfg(target_os="linux")]
    #[test]
    fn ui_w15_ordinary_cover_is_private_one_shot_and_privacy_retires_tickets(){
        let tmp=tempfile::tempdir().unwrap();let mut m=manager(tmp.path());let root=tmp.path().join("recordings");
        let a=scope(2,3,4,"DSI-1");let other=scope(9,3,4,"DSI-1");
        for reason in ["discard","focus","account","exit","expired","empty"] {
            let t=cover_fixture(&mut m,&a,&root,if reason=="empty"{b""}else{b"anonymous-data"});
            assert_eq!(m.seal_manual_for_cover(&a),Ok(t));assert_eq!(m.sealed_manual_ticket(&a),Some(t));assert!(!m.discard_sealed_manual(&other,t));
            assert!(m.save_sealed_manual(&a,t+1).is_err());assert!(m.published_asset(a.account,t).is_none());
            match reason {
                "discard"=>assert!(m.discard_sealed_manual(&a,t)),
                "focus"=>m.observe_running_scope(None),
                "account"=>m.observe_covered_scope(&other),
                "exit"=>m.clear_sealed_replay(),
                "expired"=>m.sealed_manual.as_mut().unwrap().expires=Instant::now(),
                _=>{assert!(m.save_sealed_manual(&a,t).is_ok());
                    m.wait_for_save_for_test(Duration::from_secs(2));assert!(m.save_receipt(&a,t).unwrap().result.is_err());}
            }
            assert!(m.save_sealed_manual(&a,t).is_err());assert!(m.published_asset(a.account,t).is_none());
        }
    }
    #[cfg(target_os="linux")]
    #[test]
    fn ui_w15_manual_qam_stop_one_actual_mkv_receipt(){
        use std::os::unix::fs::PermissionsExt;
        let ffmpeg=find_executable_in_path("ffmpeg").expect("B4 needs ffmpeg");
        assert!(find_executable_in_path("ffprobe").is_some(),"B4 needs ffprobe");
        let tmp=tempfile::tempdir().unwrap();let raw=tmp.path().join("red.mkv");
        assert!(media_command(&ffmpeg).args(["-nostdin","-v","error","-f","lavfi","-i",
            "color=c=red:s=16x16:r=10:d=1","-an","-c:v","ffv1"]).arg(&raw).status().unwrap().success());
        // Controlled remux failure only. Verification decodes genuine silent
        // fixture bytes with the real ffmpeg; publication must return MKV.
        let wrapper=tmp.path().join("synthetic-remux-failure");
        fs::write(&wrapper,format!("#!/bin/sh\nfor a do if [ \"$a\" = -movflags ]; then exit 1; fi; done\nexec '{}' \"$@\"\n",
            ffmpeg.display())).unwrap();
        fs::set_permissions(&wrapper,fs::Permissions::from_mode(0o700)).unwrap();
        let root=tmp.path().join("recordings");let a=scope(2,3,4,"DSI-1");let mut m=manager(tmp.path());
        m.backend_override.as_mut().unwrap().ffmpeg=Some(wrapper);
        let t=cover_fixture(&mut m,&a,&root,&fs::read(raw).unwrap());
        let job=m.save_sealed_manual(&a,t).unwrap();
        assert!(m.save_sealed_manual(&a,t).is_err());assert!(!m.discard_sealed_manual(&a,t));
        m.wait_for_save_for_test(Duration::from_secs(18));
        let asset=m.published_asset(a.account,job.job_id).expect("verified real output path");
        assert_eq!(asset.container,RecordingAssetContainer::Matroska);assert!(!job.expected_path.exists());
        assert_eq!(asset.path,job.expected_path.with_extension("mkv"));
        assert_eq!(m.save_receipt(&a,t).unwrap().result.unwrap(),asset.path);
    }
    #[test]
    fn ui_w13_publication_permit_revoked_or_duplicate_never_executes(){
        let permit=PublicationPermit::new();permit.revoke();
        assert!(permit.publish::<()>(||panic!("revoked")).is_err());
        let permit=PublicationPermit::new();
        assert_eq!(permit.publish(||Ok(7)).unwrap(),7);
        assert!(permit.publish::<()>(||panic!("duplicate")).is_err());
    }
    #[test]
    fn ui_w10_rolling_capture_gap_and_revoked_timeline_cannot_rearm(){
        let dir=tempfile::tempdir().unwrap();let l=ledger(dir.path());let base=Instant::now();let wall=SystemTime::now();
        frame_range(&l,base,wall,0,20);closed(&l,0,0,2000);frame_range(&l,base,wall,21,25);
        // A full two-second cut still needs the open tail; stopping cannot
        // turn that unclosed interval into a usable replay.
        let a=l.admit_at(2,base+Duration::from_millis(2500)).unwrap();
        l.finish();
        assert_eq!(a.wait_closed().unwrap_err(),"Capture ended before requested replay interval sealed");
        assert!(l.admit_at(30,base+Duration::from_millis(2500)).is_err());
        assert!(l.note_frame(base+Duration::from_millis(2600),wall+Duration::from_millis(2600)).is_err());
        let b=ledger(dir.path());frame_range(&b,base,wall,0,1);
        assert!(b.note_frame(base+Duration::from_millis(500),wall+Duration::from_millis(500)).is_err());
        assert!(!b.healthy());
    }
}


#[cfg(all(test,target_os="linux"))]
mod ui_w12_publication_tests{
    use super::*;
    #[test]
    fn fixture_asset_is_owner_bound_no_overwrite_and_detects_replaced_bytes(){
        let dir=tempfile::tempdir().unwrap();
        let scope=RecordingScope{account:7,app_id:42,session:3,output:"DSI-1".to_owned()};
        let actual=dir.path().join("actual.mkv");
        // Test the index only. These are not media and never claim decode success.
        fs::write(&actual,b"synthetic receipt fixture").unwrap();
        let job=next_recording_save_job();
        assert!(next_recording_save_job()>job);
        let receipt=persist_published_asset(dir.path(),&scope,job,&actual,2000).unwrap();
        assert_eq!(receipt.container,RecordingAssetContainer::Matroska);
        assert_eq!(receipt.path,actual);
        assert_eq!(receipt.sha256.len(),64);
        assert_eq!(read_published_asset(dir.path(),7,job),Some(receipt));
        assert!(read_published_asset(dir.path(),8,job).is_none());
        assert!(persist_published_asset(dir.path(),&scope,job,&actual,5000).is_err());
        fs::write(&actual,b"different synthetic bytes").unwrap();
        assert!(read_published_asset(dir.path(),7,job).is_none());
    }

    #[test]
    fn m29s_retire_published_asset_removes_only_deleted_owner_stamp_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let scope_7 = RecordingScope { account: 7, app_id: 42, session: 3, output: "DSI-1".to_owned() };
        let scope_8 = RecordingScope { account: 8, app_id: 42, session: 4, output: "DSI-1".to_owned() };

        let clip_deleted = root.join("aurora_clip_42_100.mp4");
        let clip_active = root.join("aurora_clip_42_200.mp4");
        let clip_other = root.join("aurora_clip_42_300.mkv");
        fs::write(&clip_deleted, b"synthetic deleted clip bytes").unwrap();
        fs::write(&clip_active, b"synthetic active clip bytes!").unwrap();
        fs::write(&clip_other, b"synthetic other owner clip").unwrap();

        let job_deleted = next_recording_save_job();
        let job_active = next_recording_save_job();
        let job_other = next_recording_save_job();

        let receipt_deleted = persist_published_asset(&root, &scope_7, job_deleted, &clip_deleted, 2000).unwrap();
        let receipt_active = persist_published_asset(&root, &scope_7, job_active, &clip_active, 3000).unwrap();
        let receipt_other = persist_published_asset(&root, &scope_8, job_other, &clip_other, 4000).unwrap();

        let deleted_stamp = TrimSourceStamp::read(&clip_deleted).unwrap();
        let active_stamp = TrimSourceStamp::read(&clip_active).unwrap();
        assert_eq!(
            TrimSourceStamp::from_metadata(&fs::symlink_metadata(&clip_deleted).unwrap()),
            Some(deleted_stamp)
        );
        assert_eq!(receipt_deleted.publication_stamp(), deleted_stamp);

        let index_dir = root.join(".assets-v1");
        let json_deleted = index_dir.join(format!("7-{job_deleted}.json"));
        let json_active = index_dir.join(format!("7-{job_active}.json"));
        let json_other = index_dir.join(format!("8-{job_other}.json"));
        assert!(json_deleted.exists() && json_active.exists() && json_other.exists());

        // Active recording on disk must never have its receipt retired.
        assert_eq!(retire_published_asset(&root, 7, &clip_deleted, deleted_stamp).unwrap(), 0);
        assert!(json_deleted.exists());
        assert_eq!(read_published_asset(&root, 7, job_deleted), Some(receipt_deleted));

        // Remove the deleted clip file, then verify wrong owners and mismatched stamps fail closed.
        fs::remove_file(&clip_deleted).unwrap();
        assert_eq!(retire_published_asset(&root, 0, &clip_deleted, deleted_stamp).unwrap(), 0);
        assert_eq!(retire_published_asset(&root, 8, &clip_deleted, deleted_stamp).unwrap(), 0);
        assert_eq!(retire_published_asset(&root, 7, &clip_deleted, active_stamp).unwrap(), 0);
        assert!(json_deleted.exists());

        // Exact owner/path/stamp retires only the deleted clip's receipt.
        assert_eq!(retire_published_asset(&root, 7, &clip_deleted, deleted_stamp).unwrap(), 1);
        assert!(!json_deleted.exists());
        assert!(json_active.exists());
        assert!(json_other.exists());

        let owned_7 = owned_recording_assets(&root, 7);
        assert_eq!(owned_7.len(), 1);
        assert_eq!(owned_7.get(&clip_active), Some(&receipt_active));
        let storage_7 = storage_owned_recording_assets(&root, 7, || true, |_| true).unwrap();
        assert_eq!(storage_7.len(), 1);
        assert_eq!(storage_7.get(&clip_active), Some(&receipt_active));
        let owned_8 = owned_recording_assets(&root, 8);
        assert_eq!(owned_8.len(), 1);
        assert_eq!(owned_8.get(&clip_other), Some(&receipt_other));

        // Repeat retirement is an idempotent no-op.
        assert_eq!(retire_published_asset(&root, 7, &clip_deleted, deleted_stamp).unwrap(), 0);
        assert!(json_active.exists() && json_other.exists());
    }

    #[test]
    fn m29s_retire_published_asset_handles_replaced_path_missing_index_and_symlinks() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let scope = RecordingScope { account: 7, app_id: 42, session: 5, output: "DSI-1".to_owned() };

        // Same path replaced by a newer recording: retire only the old stamp's receipt.
        let clip = root.join("aurora_clip_42_500.mp4");
        fs::write(&clip, b"old recording bytes").unwrap();
        let job_old = next_recording_save_job();
        let _old_receipt = persist_published_asset(&root, &scope, job_old, &clip, 1500).unwrap();
        let old_stamp = TrimSourceStamp::read(&clip).unwrap();

        let index_dir = root.join(".assets-v1");
        let recovery_note = index_dir.join(format!("recovery-7-{job_old}.json"));
        fs::write(&recovery_note, b"{}").unwrap();
        fs::set_permissions(&recovery_note, fs::Permissions::from_mode(0o600)).unwrap();

        fs::remove_file(&clip).unwrap();
        fs::write(&clip, b"brand new replacement recording bytes").unwrap();
        let job_new = next_recording_save_job();
        let new_receipt = persist_published_asset(&root, &scope, job_new, &clip, 2500).unwrap();

        assert_eq!(retire_published_asset(&root, 7, &clip, old_stamp).unwrap(), 1);
        assert!(!index_dir.join(format!("7-{job_old}.json")).exists());
        assert!(index_dir.join(format!("7-{job_new}.json")).exists());
        assert!(recovery_note.exists());
        assert_eq!(read_published_asset(&root, 7, job_new), Some(new_receipt));

        // Missing `.assets-v1` directory is never created.
        let empty_root = root.join("empty-root");
        fs::create_dir(&empty_root).unwrap();
        assert_eq!(
            retire_published_asset(&empty_root, 7, &empty_root.join("aurora_clip_42_1.mp4"), old_stamp)
                .unwrap(),
            0
        );
        assert!(!empty_root.join(".assets-v1").exists());

        // Symlinked `.assets-v1` directory is rejected without touching its target.
        let sym_root = root.join("sym-root");
        let outside = root.join("outside-assets");
        fs::create_dir(&sym_root).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();
        let outside_file = outside.join("7-99.json");
        fs::write(&outside_file, b"untouched").unwrap();
        std::os::unix::fs::symlink(&outside, sym_root.join(".assets-v1")).unwrap();
        assert!(
            retire_published_asset(&sym_root, 7, &sym_root.join("aurora_clip_42_1.mp4"), old_stamp)
                .is_err()
        );
        assert!(outside_file.exists());

        // Symlinked receipt entry inside a real `.assets-v1` is never followed or unlinked.
        let link_receipt = index_dir.join("7-888888.json");
        std::os::unix::fs::symlink(&outside_file, &link_receipt).unwrap();
        assert_eq!(retire_published_asset(&root, 7, &clip, old_stamp).unwrap(), 0);
        assert!(fs::symlink_metadata(&link_receipt).is_ok());
        assert!(outside_file.exists());
    }
}


#[cfg(test)]
mod w28_prior_window_cover_tests {
    use super::*;

    const JOB: u64 = 41;

    fn scope() -> RecordingScope {
        RecordingScope { account: 7, app_id: 42, session: 3, output: "synthetic".into() }
    }

    fn source() -> Arc<ReplayLedger> {
        Arc::new(ReplayLedger::new(PathBuf::new(), String::new()))
    }

    fn frozen(sealed_at: Instant) -> ReplayLedgerState {
        ReplayLedgerState {
            source_stopped: true,
            closed: [(0,0,15_000), (1,15_000,30_000)].into_iter().map(|(seq,start_ms,end_ms)|
                ClosedReplaySegment { seq, start_ms, end_ms, closed_at:sealed_at, path:PathBuf::new(),
                    stamp:TrimSourceStamp { len:1, modified:UNIX_EPOCH, #[cfg(unix)] unix:(0,0,0,0) },
                }).collect(),
            ..ReplayLedgerState::default()
        }
    }

    fn admit(ledger: &Arc<ReplayLedger>, owner: RecordingScope, end: u64, deadline: Instant)
        -> (AsyncSaveStatus, PublicationPermit)
    {
        let mut status = AsyncSaveStatus::default();
        status.scoped_pending.insert(JOB, owner);
        status.replay_reads.insert(JOB, Arc::new(ReplayReadTicket {
            source:Arc::downgrade(ledger), begin:0, end, pending_audio_generation:None, deadline:OnceLock::from(deadline), seal:Mutex::new(None),
        }));
        let permit = PublicationPermit::new();
        status.save_permits.insert(JOB, permit.clone());
        (status, permit)
    }

    #[test]
    fn w28_ordinary_cover_carries_exact_full_old_job_once_without_new_authority() {
        let sealed_at = Instant::now();
        let cutoff = sealed_at + Duration::from_millis(10);
        let deadline = sealed_at + Duration::from_secs(6);
        let ledger = source();
        let owner = scope();
        let (status, permit) = admit(&ledger, owner.clone(), 30_000, deadline);
        assert_eq!(status.carry_precover_replays(&owner, &ledger, &frozen(sealed_at), cutoff), Some(deadline));
        assert_eq!(status.replay_reads[&JOB].seal.lock().unwrap().as_ref().unwrap().sealed_at, sealed_at);
        assert!(permit.not_expired_at(cutoff));
        assert!(!permit.not_expired_at(deadline));
        assert_eq!(permit.publish(|| Ok(7)), Ok(7));
        assert!(permit.publish::<()>(|| panic!("duplicate publication")).is_err());
        assert_eq!(status.carry_precover_replays(&owner, &ledger, &frozen(sealed_at), cutoff), None);
        assert_eq!(status.save_permits.len(), 1);
    }

    #[test]
    fn w52_replay_terminal_receipt_is_original_scope_and_frozen_duration_only() {
        let now=Instant::now();
        let ledger=source();
        let owner=scope();
        let (mut status,permit)=admit(&ledger,owner.clone(),30_000,now+Duration::from_secs(6));
        status.in_flight=1;
        let mut other=owner.clone();other.session+=1;
        let path=PathBuf::from("synthetic-replay.mp4");
        let shared=Mutex::new(status);
        record_scoped_save_receipt(&shared,JOB,Some(other.app_id),Some(path.clone()),Some(other.clone()),
            Ok(Some(path.clone())),Some(30_000),None);
        assert!(shared.lock().unwrap().completed.is_empty());
        assert_eq!(shared.lock().unwrap().scoped_pending.get(&JOB),Some(&owner));
        assert_eq!(shared.lock().unwrap().in_flight,1);
        assert!(permit.valid());
        record_scoped_save_receipt(&shared,JOB,Some(owner.app_id),Some(path.clone()),Some(owner.clone()),
            Ok(Some(path.clone())),Some(30_001),None);
        let status=shared.lock().unwrap();
        let receipt=&status.completed[&JOB];
        assert_eq!(receipt.scope.as_ref(),Some(&owner));
        assert!(receipt.result.is_err() && receipt.duration_ms.is_none());
        assert!(receipt.recovery_path.is_none()); // the proposed name is not recovery evidence
        assert!(status.last_completed_clip.is_none() && status.scoped_pending.is_empty());
        assert_eq!(status.in_flight,0);
        assert_eq!(status.pending_delivery.len(),1);
    }

    #[test]
    fn w52_explicit_stop_of_carried_replay_does_not_revoke_unrelated_save() {
        let now=Instant::now();
        let ledger=source();
        let owner=scope();
        let (mut status,permit)=admit(&ledger,owner.clone(),30_000,now+Duration::from_secs(6));
        let manual=PublicationPermit::new();
        let foreign=PublicationPermit::new();
        let mut other=owner.clone();other.session+=1;
        status.scoped_pending.insert(JOB+1,owner.clone());
        status.save_permits.insert(JOB+1,manual.clone());
        status.scoped_pending.insert(JOB+2,other.clone());
        status.save_permits.insert(JOB+2,foreign.clone());
        status.replay_reads.insert(JOB+2,Arc::new(ReplayReadTicket {
            source:Arc::downgrade(&ledger),begin:1,end:30_001,
            pending_audio_generation:None,deadline:OnceLock::from(now+Duration::from_secs(6)),seal:Mutex::new(None)
        }));
        // A carried replay may survive the ordinary cover edge. A subsequent
        // explicit stop must retire just that exact session's replay permits.
        status.revoke_replays_for_scope(&owner);
        assert!(!permit.valid());
        assert!(manual.valid() && foreign.valid());
        assert!(permit.publish::<()>(|| panic!("stopped old replay")).is_err());
        assert_eq!(status.scoped_pending.get(&JOB),Some(&owner));
        assert!(status.completed.is_empty()); // wait for real terminal worker, no optimistic success
        #[cfg(target_os="linux")]
        {
            let (mut pending,carried)=admit(&ledger,owner.clone(),30_000,now+Duration::from_secs(6));
            let survivor=PublicationPermit::new();
            pending.scoped_pending.insert(JOB+1,owner.clone());
            pending.save_permits.insert(JOB+1,survivor.clone());
            let mut manager=RecordingManager::in_memory_for_test(RecordingConfig::default(),BackendCaps::default());
            *manager.async_save.lock().unwrap()=pending;
            manager.covered=Some(CoveredRecordingScope {scope:owner.clone(),
                expires:now+Duration::from_secs(6),background_replay:true});
            assert!(!manager.background_armed && carried.valid());
            manager.stop_background_capture();
            assert!(!carried.valid() && survivor.valid());
            assert!(manager.covered.is_none());
            assert!(manager.async_save.lock().unwrap().completed.is_empty());
        }
    }

    #[test]
    fn w28_ordinary_cover_denies_incomplete_mismatched_expired_and_revoked_jobs() {
        let cutoff = Instant::now();
        let deadline = cutoff + Duration::from_secs(6);
        let ledger = source();
        let owner = scope();
        for case in ["short", "open", "gap", "late", "expired", "scope-account", "scope-game",
            "scope-launch", "scope-output", "source", "job", "no-read", "nonordinary", "revoked", "consumed"]
        {
            let mut actual = owner.clone();
            match case {
                "scope-account" => actual.account += 1,
                "scope-game" => actual.app_id += 1,
                "scope-launch" => actual.session += 1,
                "scope-output" => actual.output.push_str("-other"),
                _ => {}
            }
            let (mut status, permit) = admit(&ledger, actual,
                if case == "short" { 29_999 } else { 30_000 },
                if case == "expired" { cutoff } else { deadline });
            let mut proof = frozen(if case == "late" { cutoff+Duration::from_millis(1) } else { cutoff });
            if case == "open" { proof.closed.pop_back(); }
            if case == "gap" { proof.closed[1].start_ms += 1; }
            if case == "job" { status.scoped_pending.remove(&JOB); }
            if case == "no-read" {
                Arc::get_mut(status.replay_reads.get_mut(&JOB).unwrap()).unwrap().deadline = OnceLock::new();
            }
            if case == "nonordinary" { proof.source_stopped = false; }
            if case == "revoked" { permit.revoke(); }
            if case == "consumed" { assert!(permit.publish(|| Ok(())).is_ok()); }
            let observed_source = if case == "source" { source() } else { ledger.clone() };
            assert_eq!(status.carry_precover_replays(&owner, &observed_source, &proof, cutoff), None, "{case}");
            assert!(permit.publish::<()>(|| panic!("unexpected publication: {case}")).is_err());
        }
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w28_ordinary_cover_fences_capture_and_hard_revocation_kills_the_carried_job() {
        let now = Instant::now();
        let ledger = source();
        let owner = scope();
        let grant = CaptureGrant::new(owner.clone(), now);
        grant.bind_replay_source(&ledger).unwrap();
        *ledger.state.lock().unwrap() = ReplayLedgerState {
            source_stopped:false, last_frame:Some(now), ..frozen(now)
        };
        let manager = RecordingManager::new_for_test(PathBuf::new(), PathBuf::new(), BackendCaps::default());
        let (status, permit) = admit(&ledger, owner.clone(), 30_000, now + Duration::from_secs(6));
        *manager.async_save.lock().unwrap() = status;
        {
            let (cutoff, state) = grant.fence_background_cover(&owner, &ledger, || now).unwrap();
            assert!(state.source_stopped);
            assert!(manager.async_save.lock().unwrap()
                .carry_precover_replays(&owner, &ledger, &state, cutoff).is_some());
        }
        assert!(!grant.valid());
        assert!(grant.submit_if_current::<()>(|| panic!("post-cover frame")).is_err());
        manager.revoke_save_permits();
        assert!(permit.publish::<()>(|| panic!("after hard revocation")).is_err());
    }
}

#[cfg(test)]
mod w33_qam_readback_tests {
    use super::*;

    fn fixture() -> (RecordingManager, RecordingScope) {
        let caps = BackendCaps {
            recorder: Some(RecorderBackend::NativeGameCaptureFfmpeg {
                ffmpeg: PathBuf::from("synthetic-encoder"),
                encoder: VideoEncoder::X264,
            }),
            ..BackendCaps::default()
        };
        let config = RecordingConfig {
            mode: RecordingMode::Manual,
            ..RecordingConfig::default()
        };
        let scope = RecordingScope {
            account: 7,
            app_id: 42,
            session: 9,
            output: "synthetic".into(),
        };
        let mut manager = RecordingManager::in_memory_for_test(config, caps);
        manager.observed = Some((scope.clone(), Instant::now()));
        (manager, scope)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn native_manual_terminal_fault_survives_stop_order() {
        for (errno, reason) in [
            (Some(libc::ENOSPC), RECORDING_VOLUME_FULL),
            (Some(libc::EDQUOT), RECORDING_FILESYSTEM_QUOTA),
            (Some(libc::EPIPE), "Recording process exited unexpectedly"),
            (None, "Recording process exited unexpectedly"), // child observed exited by live_ready
        ] {
            assert_native_manual_fault_orders(move || Err(errno.map_or_else(
                || io::Error::new(io::ErrorKind::UnexpectedEof, "synthetic early exit"),
                io::Error::from_raw_os_error)), false, reason, &[0, 1, 2, 3]);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_native_observed_pcm_failure_survives_scoped_manual_close() {
        use crate::app::client_lifecycle::RecordingSaveFailure as Failure;
        for (observed, expected, class, key) in [
            (Some("game playback changed audio output"), MANUAL_PCM_OUTPUT_CHANGED, Failure::GameOutputChanged,
             "Game audio output changed. Restore it and review recording again, or choose video only."),
            (Some("game playback is muted"), MANUAL_PCM_MUTED, Failure::GameMuted,
             "Game audio is muted. Unmute it and review recording again, or choose video only."),
            (None, MANUAL_PCM_FAILED, Failure::GameAudio, "Game audio recording failed"),
        ] {
            // In the live case exit polling, Stop or a keyed Stop consumes the one
            // worker terminal. In the late case explicit Stop is admitted first.
            assert_native_manual_fault_orders(move || screencopy::synthetic_manual_pcm_end(true, observed),
                true, expected, &[0, 1, 3]);
            assert_native_manual_fault_orders(move || screencopy::synthetic_manual_pcm_end(false, observed),
                true, expected, &[2]);
            assert_eq!(capture_reason_key(expected, CaptureStatusKind::Unavailable), key);
            assert_eq!(Failure::from_receipt_error(expected), class);
            assert_eq!(class.message(), i18n::tr_for_language(i18n::language(), key));
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn assert_native_manual_fault_orders(
        failure: impl Fn() -> io::Result<u64> + Send + Copy + 'static,
        expects_audio: bool, reason: &'static str, orders: &[usize],
    ) {
        // 0: worker ended, exit poll first. 1: worker ended, Stop first.
        // 2: Stop admitted while healthy; real failure arrives during close.
        // 3: the keyed Stop must reject an old attempt before consuming this one.
        for &order in orders {
            let (mut manager, scope) = fixture();
            let mut grant = CaptureGrant::new(scope.clone(), Instant::now());
            grant.mode = Some(RecordingMode::Manual);
            manager.consent = Some(grant);
            manager.capture_scope = Some(scope.clone());
            manager.manual_attempt_serial = 9;
            manager.state = RecordingState::Recording { started_unix_secs: 12, app_id: Some(scope.app_id) };
            manager.active_output = Some(PathBuf::from("synthetic-not-created.mp4"));
            let (release, gate) = std::sync::mpsc::channel();
            let worker = screencopy::Capture::synthetic_started_worker(expects_audio, move |_| {
                gate.recv_timeout(Duration::from_secs(3)).expect("bounded synthetic release");
                failure()
            });
            assert_eq!(worker.audio_expected(), expects_audio);
            *manager.child.lock().unwrap() = Some(Capture::Native(worker));
            assert_eq!(manager.active_scope(), Some(scope.clone()));
            let other = RecordingScope { session: scope.session + 1, ..scope.clone() };
            if order == 2 {
                assert!(manager.stop_and_save_scoped_with_close_notice(&scope, 1).unwrap().is_some());
                release.send(()).unwrap();
            } else {
                release.send(()).unwrap();
                let until = Instant::now() + Duration::from_secs(2);
                loop {
                    let fault = manager.child.lock().unwrap().as_ref().and_then(Capture::manual_terminal_fault);
                    if fault == Some(reason) { break; }
                    assert!(Instant::now() < until, "missing worker fault");
                    std::thread::yield_now();
                }
                let other_owner = RecordingScope { account: scope.account + 1, ..scope.clone() };
                assert_eq!(manager.reconcile_current_capture_exit(Some(&other_owner)), None);
                assert!(manager.stop_and_save_scoped(&other_owner).is_err());
                assert_eq!(manager.reconcile_current_capture_exit(Some(&other)), None);
                assert!(manager.stop_and_save_scoped(&other).is_err());
                assert_eq!(manager.try_state_for_scope(&scope), Some(RecordingState::Unavailable { reason }));
                if order == 0 {
                    assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), Some(reason));
                    assert!(manager.stop_and_save_scoped_with_close_notice(&scope, 1).is_err());
                } else if order == 1 {
                    assert_eq!(manager.stop_and_save_scoped_with_close_notice(&scope, 1).err(), Some(reason));
                } else {
                    assert!(matches!(manager.stop_manual_key(&scope, 8, 1),
                        Err(ManualKeyStopError::Failed("Recording scope changed or expired"))));
                    assert!(matches!(manager.stop_manual_key(&scope, 9, 1),
                        Err(ManualKeyStopError::Failed(actual)) if actual == reason));
                }
            }
            manager.wait_for_save_for_test(Duration::from_secs(2));
            assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), None);
            let receipt = manager.take_completed_save_receipt().expect("one original terminal receipt");
            assert_eq!(receipt.scope.as_ref(), Some(&scope));
            assert_eq!(receipt.result.err(), Some(reason));
            assert!(receipt.duration_ms.is_none() && receipt.recovery_path.is_none());
            assert!(manager.take_completed_save_receipt().is_none());
            assert!(manager.take_manual_closed(Some(&scope), 1).is_none());
            assert!(manager.take_manual_closed(Some(&other), 1).is_none());
            assert!(manager.last_completed_clip().is_none());
            assert!(manager.async_save.lock().unwrap().save_permits.is_empty());
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn native_manual_clean_stop_keeps_exact_frame_receipt() {
        let (_, scope) = fixture();
        let mut capture = Capture::Native(screencopy::Capture::synthetic_started_worker(false, |stop| {
            let until = Instant::now() + Duration::from_secs(2);
            while !stop.load(Ordering::Acquire) {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            Ok(37)
        }));
        let receipt = capture.close_manual().unwrap();
        assert_eq!(receipt.frames, Some(37));
        assert!(receipt.accepts_decode(37));
        assert!(!receipt.accepts_decode(36) && !receipt.accepts_decode(0));
        assert_eq!(capture.close_manual().unwrap().frames, receipt.frames); // cached join
        assert_eq!(capture.manual_terminal_fault(), None);
        let (send, closed) = std::sync::mpsc::sync_channel(1);
        record_explicit_manual_close(Some(send), receipt, &PublicationPermit::new(), Some(&scope), 9);
        assert_eq!(closed.try_recv(), Ok(9));
        assert!(closed.try_recv().is_err());
    }

    #[test]
    fn w53_m30zb_orphan_or_corrupt_ring_entries_do_not_block_restart() {
        let root = tempfile::tempdir().unwrap();
        let permanent = root.path().join("aurora_clip_42_100.mp4");
        let orphan = root.path().join(RING_SUBDIR_NAME).join("session-orphan");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(&permanent, b"saved").unwrap();
        let segment = orphan.join("ring_42_000001.ts");
        fs::write(&segment, b"broken-segment").unwrap();
        // Two direct entries fit exactly. A full scan exhausts the same entry
        // budget inside the orphan; no platform-specific chmod or 8193 files.
        assert_eq!(scoped_recording_usage(root.path(), InventoryScope::WithRing, 2, || Ok(()))
            .unwrap_err().to_string(), "Recording inventory too large");
        assert_eq!(scoped_recording_usage(root.path(), InventoryScope::SavedOnly, 2, || Ok(())).unwrap().saved_bytes, 5);
        let budget = std::cell::Cell::new(4);
        let start_check = || {
            let next = budget.get();
            if next == 0 { return Err(io::ErrorKind::TimedOut.into()); }
            budget.set(next - 1);
            Ok(())
        };
        // Manual and background both call this permanent-only quota gate.
        assert_eq!(capture_storage_remaining(root.path(), 9, start_check).unwrap(), 4);
        assert_eq!(capture_storage_remaining(root.path(), 4, || Ok(())).unwrap(), 0);
        assert_eq!(capture_storage_remaining(root.path(), 20, || Err(io::ErrorKind::Interrupted.into()))
            .unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(recording_usage(root.path()).unwrap().ring_bytes, 14);
        assert_eq!(fs::read(permanent).unwrap(), b"saved");
        assert_eq!(fs::read(segment).unwrap(), b"broken-segment");
    }

    #[test]
    fn w53_m30zb_off_transition_and_consumed_error_restore_quiet_summary_and_idle_readback() {
        let (mut m, scope) = fixture();
        let tmp = tempfile::tempdir().unwrap();
        m.config_path = Some(tmp.path().join("config.json"));
        let set_mode = |m: &mut RecordingManager, mode| {
            let cfg = RecordingConfig { mode, ..m.config.clone() };
            assert_eq!(m.update_config_detailed(cfg).unwrap().mode, mode);
        };
        // Fail the real manual entry before it can open a source, then return
        // to the same observed game without reviving the previous attempt.
        let caps = m.backend_override.replace(BackendCaps::default());
        assert!(m.start_manual_scoped(&scope, 1).is_err());
        m.backend_override = caps;
        assert!(matches!(m.scope_capability_readback(&scope).unwrap().phase, RecordingReadbackPhase::Failed { .. }));
        set_mode(&mut m, RecordingMode::Off);
        set_mode(&mut m, RecordingMode::Manual);
        m.observed = Some((scope.clone(), Instant::now()));
        assert_eq!(m.scope_capability_readback(&scope).unwrap().phase, RecordingReadbackPhase::Idle);

        m.observe_running_scope(None);
        record_async_save_outcome(&m.async_save, Err("synthetic save error"));
        record_async_save_outcome(&m.async_save, Err(USER_CANCELLED));
        set_mode(&mut m, RecordingMode::Off);
        assert!(!m.confirmed_off_quiet());
        assert_eq!(m.take_completed_save_receipt().unwrap().result, Err("synthetic save error"));
        assert_eq!(m.last_error(), Some(USER_CANCELLED));
        let cancelled = m.take_completed_save_receipt().unwrap();
        assert_eq!(cancelled.result, Err(USER_CANCELLED));
        assert_eq!(m.async_save.lock().unwrap().completed.get(&cancelled.job_id), Some(&cancelled));
        assert!(m.confirmed_off_quiet());
        assert!(m.take_completed_save_receipt().is_none());

        #[cfg(target_os = "linux")]
        {
            set_mode(&mut m, RecordingMode::Manual);
            // Reap a no-op child before installing it. No capture backend,
            // media file, compositor output or A/V device is opened.
            record_async_save_outcome(&m.async_save, Err("older receipt"));
            let mut ended = std::process::Command::new("/bin/true").spawn().unwrap();
            assert!(ended.wait().unwrap().success());
            *m.child.lock().unwrap() = Some(Capture::External(ended));
            m.state = RecordingState::Recording { started_unix_secs: 1, app_id: Some(scope.app_id) };
            assert_eq!(m.reconcile_early_exit(), Some(capture_exited_reason()));
            assert_eq!(m.last_error(), Some(capture_exited_reason()));
            assert_eq!(m.take_completed_save_receipt().unwrap().result, Err("older receipt"));
            assert!(m.take_completed_save_receipt().is_none());
            assert_eq!(m.last_error(), Some(capture_exited_reason()), "older delivery cannot acknowledge a new standalone fault");
            set_mode(&mut m, RecordingMode::Off);
            assert!(m.confirmed_off_quiet());
        }
    }

    #[test]
    fn w53_m30q_manager_drop_revokes_in_flight_save_permits_and_pcm_tail() {
        use crate::bigpicture::system::recording_audio::ManualPcmFence;
        let (mut m, scope) = fixture();
        let grant = m.authorize_scope(&scope).unwrap();
        let gate = Arc::new(ManualPcmFence::default());
        let now = Instant::now();
        assert!(gate.begin_tail(now, now + Duration::from_secs(60)));
        let permit = PublicationPermit::new().for_manual_pcm_tail(Some(gate.clone())).for_managed_save();
        let second = PublicationPermit::new().for_managed_save();
        {
            let mut s = m.async_save.lock().unwrap();
            s.in_flight = 2;
            s.save_permits.insert(31, permit.clone());
            s.save_permits.insert(32, second.clone());
            s.scoped_pending.insert(31, scope.clone());
            s.scoped_pending.insert(32, scope);
        }
        assert!(permit.valid() && second.valid() && gate.tail_current());
        drop(m);
        assert!(!grant.valid() && !gate.live() && !gate.tail_current());
        assert!(permit.publish::<()>(|| panic!("late save must not publish")).is_err());
        assert!(!second.valid());

        #[cfg(target_os = "linux")]
        {
            let (mut covered, scope) = fixture();
            let offer = PublicationPermit::new();
            covered.cover_offer = Some(CoveredReplayOffer {
                scope, expires: Instant::now() + Duration::from_secs(5), configured_mode: RecordingMode::Background,
                ceiling: 10, budget: 10, audio: false, permit: offer.clone(), source: None,
            });
            drop(covered);
            assert!(!offer.valid());
            let (mut sealed, scope) = fixture();
            let parent = tempfile::tempdir().unwrap();
            let private = Arc::new(tempfile::tempdir_in(parent.path()).unwrap());
            let marker = private.path().join("recovery-marker");
            fs::write(&marker, b"private recovery fixture").unwrap();
            sealed.sealed_manual = Some(SealedManual {
                scope, ticket: 8, expires: Instant::now() + Duration::from_secs(5),
                directory: private, staging: marker.clone(), output: parent.path().join("unpublished"),
                max_bytes: 99, remaining: 50, closed: std::thread::spawn(|| Err("synthetic close")),
            });
            drop(sealed);
            assert_eq!(fs::read(&marker).unwrap(), b"private recovery fixture");
            assert!(!parent.path().join("unpublished").exists());
        }
    }

    #[test]
    fn w53_m30q_input_route_idle_waits_for_cancelled_save_worker_exit() {
        let (mut m, scope) = fixture();
        let permit = PublicationPermit::new().for_managed_save();
        let worker = permit.4.as_ref().unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        worker.attach_worker(std::thread::spawn(move || { let _ = wait.recv(); }));
        {
            let mut s = m.async_save.lock().unwrap();
            s.in_flight = 1;
            s.scoped_pending.insert(71, scope.clone());
            s.save_permits.insert(71, permit.clone());
        }
        assert!(m.try_cancel_qam_save_job(&scope, 71));
        record_scoped_save_receipt(&m.async_save, 71, Some(scope.app_id), None, Some(scope),
            Err("synthetic interrupted save"), None, None);
        assert_eq!(m.async_save.lock().unwrap().in_flight, 0);
        assert!(!m.input_route_idle());
        assert!(m.take_completed_save_receipt().is_none());
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !worker.worker_exited() {
            assert!(Instant::now() < until, "synthetic worker did not exit");
            std::thread::yield_now();
        }
        assert_eq!(m.take_completed_save_receipt().unwrap().result, Err(USER_CANCELLED));
        assert!(m.input_route_idle());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w53_m30q_manual_scoped_with_audio_revokes_receipt_on_failure_and_drop() {
        use crate::bigpicture::system::recording_audio::{GamePlaybackOwner, ManualPcmFence};
        let (mut m, scope) = fixture();
        let receipt = || {
            let gate = Arc::new(ManualPcmFence::default());
            let owner = GamePlaybackOwner::new(42, 1, "/synthetic/game".into()).unwrap();
            let audio = RecordingAudioReceipt::confirm_with_manual_fence(&scope, 7, owner,
                true, Arc::new(|| true), Some(gate.clone())).unwrap();
            (audio, gate)
        };
        // Off fails the real start after scope admission but before any device.
        m.config.mode = RecordingMode::Off;
        let (audio, failed) = receipt();
        assert!(m.start_manual_scoped_with_audio(&scope, 1, audio).is_err());
        assert!(!failed.live());
        m.config.mode = RecordingMode::Manual;
        m.observed = Some((scope.clone(), Instant::now()));
        let (audio, active) = receipt();
        let _grant = m.authorize_scope_with_audio(&scope, audio).unwrap();
        assert!(active.live());
        drop(m);
        assert!(!active.live(), "the manager must revoke the original audio receipt");
    }

    #[test]
    fn w52_manual_stop_busy_grant_would_block_only_with_live_deadline() {
        let (_,scope)=fixture();
        let grant=CaptureGrant::new(scope,Instant::now());
        assert_eq!(grant.manual_seen_status(),ManualKeyReadiness::Ready);
        {
            let _held=grant.seen.lock().unwrap();
            assert_eq!(grant.manual_seen_status(),ManualKeyReadiness::Busy);
            grant.clock.1.store(0,Ordering::Release);
            assert_eq!(grant.manual_seen_status(),ManualKeyReadiness::Invalid);
        }
        grant.revoke();
        assert_eq!(grant.manual_seen_status(),ManualKeyReadiness::Invalid);
        let expired=CaptureGrant::new(grant.scope.clone(),
            Instant::now()-Duration::from_millis(CAPTURE_LEASE_MS+1));
        let _held=expired.seen.lock().unwrap();
        assert_eq!(expired.manual_seen_status(),ManualKeyReadiness::Invalid);
        let poisoned=CaptureGrant::new(grant.scope.clone(),Instant::now());
        let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
            let _lock=poisoned.seen.lock().unwrap();
            panic!("synthetic poisoned lease");
        }));
        assert!(result.is_err());
        assert_eq!(poisoned.manual_seen_status(),ManualKeyReadiness::Invalid);
    }

    #[cfg(target_os="linux")]
    #[test]
    fn w52_manual_stop_busy_both_actual_readback_gates_never_admit_stop() {
        let (mut manager,scope)=fixture();
        manager.capture_scope=Some(scope.clone());
        let mut grant=CaptureGrant::new(scope.clone(),Instant::now());
        grant.mode=Some(RecordingMode::Manual);
        let seen=grant.seen.clone();
        manager.consent=Some(grant);
        manager.manual_attempt_serial=41;
        manager.state=RecordingState::Recording{started_unix_secs:12,app_id:Some(scope.app_id)};
        *manager.child.lock().unwrap()=Some(Capture::FrozenFixture);
        assert_eq!(manager.manual_key_first_frame(&scope,41),ManualKeyReadiness::Ready);
        let held=seen.lock().unwrap();
        assert_eq!(manager.manual_key_first_frame(&scope,41),ManualKeyReadiness::Busy);
        assert_eq!(manager.manual_key_first_frame(&scope,42),ManualKeyReadiness::Invalid);
        assert_eq!(manager.manual_key_stop_check(&scope,41,0,||{}),
            Err(ManualKeyStopError::Failed("Recording scope changed or expired")));
        drop(held);
        assert_eq!(manager.manual_key_first_frame(&scope,41),ManualKeyReadiness::Ready);
        // First validation already passed. Deterministically take the same
        // real seen mutex between the final identity and capability checks.
        let mut second=None;
        assert_eq!(manager.manual_key_stop_check(&scope,41,3,||{second=Some(seen.lock().unwrap());}),
            Err(ManualKeyStopError::Busy));
        drop(second.take());
        assert_eq!(manager.manual_key_first_frame(&scope,41),ManualKeyReadiness::Ready);
        assert!(manager.pending_manual_close.is_none() && manager.capture_scope.as_ref()==Some(&scope));
        assert_eq!(manager.async_save.lock().unwrap().in_flight,0);
        manager.state=RecordingState::Saving;
        let held=seen.lock().unwrap();
        assert_eq!(manager.manual_key_first_frame(&scope,41),ManualKeyReadiness::Invalid);
        drop(held);
        manager.state=RecordingState::Idle;
        manager.capture_scope=None;
        manager.consent.take().unwrap().revoke();
    }

    #[test]
    fn w52_game_input_route_never_interrupts_recorder_or_waits_on_an_unknown_owner() {
        let (mut m, scope) = fixture();
        // Merely observing a current game is not recording or an input grant.
        assert!(m.input_route_idle());
        m.capture_scope = Some(scope.clone());
        assert!(!m.input_route_idle());
        m.capture_scope = None;
        for state in [RecordingState::Recording { started_unix_secs:1, app_id:Some(scope.app_id) },
            RecordingState::Unavailable { reason:"fixture" }, RecordingState::Saving] {
            m.state = state;
            assert!(!m.input_route_idle());
        }
        m.state = RecordingState::Idle;
        m.background_armed = true;
        assert!(!m.input_route_idle());
        m.background_armed = false;
        let held = m.async_save.lock().unwrap();
        assert!(!m.input_route_idle());
        drop(held);
        assert!(m.input_route_idle());
    }

    #[test]
    fn w52_confirmed_off_quiet_rejects_unknown_activity_pending_and_busy_lock() {
        let (mut manager,scope)=fixture();
        assert!(!manager.confirmed_off_quiet());
        manager.config.mode=RecordingMode::Off;
        manager.observed=None;
        assert!(manager.confirmed_off_quiet());
        for state in [RecordingState::Saving,RecordingState::Recording{started_unix_secs:1,app_id:Some(scope.app_id)},
            RecordingState::Unavailable{reason:"synthetic unknown"}] {
            manager.state=state;
            assert!(!manager.confirmed_off_quiet());
        }
        manager.state=RecordingState::Idle;
        manager.capture_scope=Some(scope.clone());
        assert!(!manager.confirmed_off_quiet());
        manager.capture_scope=None;
        manager.background_armed=true;
        assert!(!manager.confirmed_off_quiet());
        manager.background_armed=false;
        manager.start_failure=Some((scope.clone(),"synthetic failure"));
        assert!(!manager.confirmed_off_quiet());
        manager.start_failure=None;
        manager.async_save.lock().unwrap().in_flight=1;
        assert!(!manager.confirmed_off_quiet());
        manager.async_save.lock().unwrap().in_flight=0;
        manager.async_save.lock().unwrap().last_error=Some("synthetic failure");
        assert!(!manager.confirmed_off_quiet());
        manager.async_save.lock().unwrap().last_error=None;
        {
            let _busy=manager.async_save.lock().unwrap();
            assert!(!manager.confirmed_off_quiet(),"busy must not be mistaken for idle");
        }
        #[cfg(target_os="linux")]
        {
            let retired=Arc::new(AtomicBool::new(false));
            manager.ring_stopping=Some(RingStopping::from_signal(retired.clone()));
            assert!(!manager.confirmed_off_quiet());
            retired.store(true,Ordering::Release);
            assert!(manager.confirmed_off_quiet());
            let _busy=manager.child.lock().unwrap();
            assert!(!manager.confirmed_off_quiet());
        }
        assert!(manager.confirmed_off_quiet());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w52_pending_ring_failure_announces_once_and_scope_change_or_stop_retires_it() {
        let (mut manager, scope) = fixture();
        manager.config.mode = RecordingMode::Background;
        // Inject the actual asynchronous result slot; no worker, encoder,
        // storage inspection or native game source is opened by the test.
        let arm = |manager: &mut RecordingManager, scope: &RecordingScope, reason: &'static str| {
            let now = Instant::now();
            manager.observed = Some((scope.clone(), now));
            manager.capture_scope = Some(scope.clone());
            manager.consent = Some(CaptureGrant::new(scope.clone(), now));
            manager.readback_scope = Some((scope.clone(), RecordingMode::Background));
            manager.background_armed = true;
            manager.ring_issue = None;
            manager.pending_ring = Some(PendingRing {
                scope: scope.clone(),
                deadline: now + RING_START_TIMEOUT,
                cancelled: Arc::new(AtomicBool::new(false)),
                finished: Arc::new(AtomicBool::new(true)),
                result: Arc::new(Mutex::new(Some(Err(reason)))),
                worker: None,
            });
        };
        let make_synthetic_ring = |manager: &RecordingManager, grant: &CaptureGrant| {
            let ring_dir = Arc::new(tempfile::tempdir().unwrap());
            let ledger = Arc::new(ReplayLedger::new(ring_dir.path().to_owned(), "ring_synth_".into()));
            let stop_flag = Arc::new(AtomicBool::new(false));
            let ring = RingCapture {
                limits: Arc::clone(&grant.ring_limits),
                stop_flag: Arc::clone(&stop_flag),
                video: manager.config.video(),
                expected_audio: false,
                started_unix_secs: 1,
                worker: None,
                directory: ring_dir,
                children: Arc::new(Mutex::new(vec![Capture::FrozenFixture])),
                ledger,
            };
            (ring, stop_flag)
        };
        arm(&mut manager, &scope, "No first approved recording frame");
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), Some("No first approved recording frame"));
        assert!(manager.active_scope().is_none() && !manager.background_armed && manager.consent.is_none());
        assert_eq!(manager.scope_capability_readback(&scope).unwrap().phase,
            RecordingReadbackPhase::Failed { reason: "No first approved recording frame" });
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), None);
        manager.stop_background_capture();
        assert!(manager.ring_issue.is_none());
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), None);
        // A different real attempt is eligible for its own first fault.
        arm(&mut manager, &scope, "Game audio recording failed");
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), Some("Game audio recording failed"));
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), None);

        let mut next = scope.clone();
        next.session += 1;
        arm(&mut manager, &scope, "Recording storage limit reached");
        manager.observed = Some((next.clone(), Instant::now()));
        assert_eq!(manager.reconcile_current_capture_exit(Some(&next)), None);
        assert!(manager.ring_issue.is_none() && manager.consent.is_none());
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), None);

        // Explicit Stop while the synthetic start result is unconsumed:
        // the old result is retired, never interpreted as a failure notice.
        arm(&mut manager, &next, "No first approved recording frame");
        let cancelled = manager.pending_ring.as_ref().unwrap().cancelled.clone();
        manager.stop_background_capture();
        assert!(cancelled.load(Ordering::Acquire));
        assert!(manager.pending_ring.is_none() && manager.consent.is_none());
        assert_eq!(manager.reconcile_current_capture_exit(Some(&next)), None);
        assert!(manager.ring_issue.is_none());

        // 1. Synthetic held result: ordinary scope renewal keeps the live grant
        // valid, but does NOT extend the absolute start deadline; expiry revokes
        // authority, announces once, and quarantines until actual worker exit.
        let base = Instant::now();
        let (release_held, wait_held) = std::sync::mpsc::channel();
        let held_finished = Arc::new(AtomicBool::new(false));
        let held_cancelled = Arc::new(AtomicBool::new(false));
        let held_result = Arc::new(Mutex::new(None));
        let held_worker_finished = Arc::clone(&held_finished);
        let held_worker = std::thread::spawn(move || {
            let _ = wait_held.recv();
            held_worker_finished.store(true, Ordering::Release);
        });
        let held_grant = CaptureGrant::new(scope.clone(), base);
        manager.observed = Some((scope.clone(), base));
        manager.capture_scope = Some(scope.clone());
        manager.consent = Some(held_grant.clone());
        manager.readback_scope = Some((scope.clone(), RecordingMode::Background));
        manager.background_armed = true;
        manager.ring_issue = None;
        manager.pending_ring = Some(PendingRing {
            scope: scope.clone(),
            deadline: base + RING_START_TIMEOUT,
            cancelled: Arc::clone(&held_cancelled),
            finished: Arc::clone(&held_finished),
            result: Arc::clone(&held_result),
            worker: Some(held_worker),
        });
        manager.observe_running_scope(Some(scope.clone()));
        manager.poll_ring_start_at(base + Duration::from_secs(3));
        assert!(manager.pending_ring.is_some());
        assert!(!held_cancelled.load(Ordering::Acquire));
        assert_eq!(manager.scope_capability_readback(&scope).unwrap().phase, RecordingReadbackPhase::Starting);
        manager.poll_ring_start_at(base + RING_START_TIMEOUT);
        assert!(held_cancelled.load(Ordering::Acquire));
        assert!(manager.pending_ring.is_none() && !manager.background_armed && manager.consent.is_none());
        assert!(!held_grant.valid());
        assert!(manager.ring_stopping.is_some());
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), Some(RING_START_TIMEOUT_REASON));
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), None);
        manager.observed = Some((scope.clone(), Instant::now()));
        assert_eq!(manager.start_background_capture_scoped(&scope).err(), Some("Recording is busy"));
        release_held.send(()).unwrap();
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while manager.ring_stopping.as_ref().is_some_and(|s| !s.is_retired()) {
            assert!(Instant::now() < wait_deadline);
            std::thread::yield_now();
        }
        manager.sync_async_state();
        assert!(manager.ring_stopping.is_none());
        manager.stop_background_capture();

        // 2. Worker exits without storing result or setting finished (e.g. abrupt
        // panic): JoinHandle::is_finished observes actual retirement and settles cleanly.
        let now = Instant::now();
        let silent_worker = std::thread::spawn(|| {});
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while !silent_worker.is_finished() {
            assert!(Instant::now() < wait_deadline);
            std::thread::yield_now();
        }
        let silent_grant = CaptureGrant::new(scope.clone(), now);
        manager.observed = Some((scope.clone(), now));
        manager.capture_scope = Some(scope.clone());
        manager.consent = Some(silent_grant.clone());
        manager.readback_scope = Some((scope.clone(), RecordingMode::Background));
        manager.background_armed = true;
        manager.ring_issue = None;
        manager.pending_ring = Some(PendingRing {
            scope: scope.clone(),
            deadline: now + RING_START_TIMEOUT,
            cancelled: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(false)),
            result: Arc::new(Mutex::new(None)),
            worker: Some(silent_worker),
        });
        assert_eq!(
            manager.reconcile_current_capture_exit(Some(&scope)),
            Some("Replay capture ended unsuccessfully")
        );
        assert!(manager.pending_ring.is_none() && manager.ring_stopping.is_none());
        assert!(!manager.background_armed && manager.consent.is_none() && !silent_grant.valid());
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), None);
        manager.stop_background_capture();

        // 3. Timeout then Stop: Stop clears the fault notice but keeps truthful
        // Stopping/quarantine until actual worker retirement, denying new starts
        // and never auto-rearming once the worker exits.
        let (release_stop, wait_stop) = std::sync::mpsc::channel();
        let stop_cancelled = Arc::new(AtomicBool::new(false));
        let stop_finished = Arc::new(AtomicBool::new(false));
        let stop_result = Arc::new(Mutex::new(None));
        let stop_worker_finished = Arc::clone(&stop_finished);
        let stop_worker = std::thread::spawn(move || {
            let _ = wait_stop.recv();
            stop_worker_finished.store(true, Ordering::Release);
        });
        let now = Instant::now();
        manager.observed = Some((scope.clone(), now));
        manager.capture_scope = Some(scope.clone());
        manager.consent = Some(CaptureGrant::new(scope.clone(), now));
        manager.readback_scope = Some((scope.clone(), RecordingMode::Background));
        manager.background_armed = true;
        manager.ring_issue = None;
        manager.pending_ring = Some(PendingRing {
            scope: scope.clone(),
            deadline: now - Duration::from_millis(1),
            cancelled: Arc::clone(&stop_cancelled),
            finished: Arc::clone(&stop_finished),
            result: Arc::clone(&stop_result),
            worker: Some(stop_worker),
        });
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), Some(RING_START_TIMEOUT_REASON));
        assert!(stop_cancelled.load(Ordering::Acquire));
        manager.stop_background_capture();
        assert!(manager.ring_issue.is_none());
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), None);
        assert_eq!(manager.scope_capability_readback(&scope).unwrap().phase, RecordingReadbackPhase::Stopping);
        assert!(!manager.recording_review_ready());
        manager.observed = Some((scope.clone(), Instant::now()));
        assert_eq!(manager.start_background_capture_scoped(&scope).err(), Some("Recording is busy"));

        // Inject a late synthetic Ok(ring) into the quarantined pending slot before
        // the worker exits: poll must stop/drop it, never install or rearm.
        let late_quarantine_grant = CaptureGrant::new(scope.clone(), Instant::now());
        let (late_q_ring, late_q_stop) = make_synthetic_ring(&manager, &late_quarantine_grant);
        *stop_result.lock().unwrap() = Some(Ok(late_q_ring));
        manager.sync_async_state();
        assert!(manager.ring.is_none() && !manager.background_armed);
        release_stop.send(()).unwrap();
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while manager.ring_stopping.as_ref().is_some_and(|s| !s.is_retired()) {
            assert!(Instant::now() < wait_deadline);
            std::thread::yield_now();
        }
        manager.sync_async_state();
        assert!(late_q_stop.load(Ordering::Acquire));
        assert!(manager.ring_stopping.is_none() && manager.ring.is_none() && !manager.background_armed);
        assert_eq!(manager.scope_capability_readback(&scope).unwrap().phase, RecordingReadbackPhase::Idle);

        // 4. Late success after deadline and after focus loss: both worker-side
        // publish_pending_ring_result and poll-side verdict reject and drop the build.
        let now = Instant::now();
        let dl_grant = CaptureGrant::new(scope.clone(), now);
        let (late_ring_a, late_stop_a) = make_synthetic_ring(&manager, &dl_grant);
        let slot_a = Mutex::new(None);
        assert!(!publish_pending_ring_result(
            &AtomicBool::new(false),
            &dl_grant,
            now,
            now,
            &slot_a,
            Ok(late_ring_a),
        ));
        assert!(late_stop_a.load(Ordering::Acquire) && slot_a.lock().unwrap().is_none());

        let (late_ring_b, late_stop_b) = make_synthetic_ring(&manager, &dl_grant);
        dl_grant.revoke();
        let slot_b = Mutex::new(None);
        assert!(!publish_pending_ring_result(
            &AtomicBool::new(false),
            &dl_grant,
            now + RING_START_TIMEOUT,
            now,
            &slot_b,
            Ok(late_ring_b),
        ));
        assert!(late_stop_b.load(Ordering::Acquire) && slot_b.lock().unwrap().is_none());

        let poll_grant = CaptureGrant::new(scope.clone(), now);
        let (late_ring_c, late_stop_c) = make_synthetic_ring(&manager, &poll_grant);
        manager.observed = Some((scope.clone(), now));
        manager.capture_scope = Some(scope.clone());
        manager.consent = Some(poll_grant.clone());
        manager.readback_scope = Some((scope.clone(), RecordingMode::Background));
        manager.background_armed = true;
        manager.ring_issue = None;
        manager.pending_ring = Some(PendingRing {
            scope: scope.clone(),
            deadline: now - Duration::from_millis(1),
            cancelled: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(true)),
            result: Arc::new(Mutex::new(Some(Ok(late_ring_c)))),
            worker: None,
        });
        assert_eq!(manager.reconcile_current_capture_exit(Some(&scope)), Some(RING_START_TIMEOUT_REASON));
        assert!(manager.ring.is_none() && !manager.background_armed && !poll_grant.valid());
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while manager.ring_stopping.as_ref().is_some_and(|s| !s.is_retired()) {
            assert!(Instant::now() < wait_deadline);
            std::thread::yield_now();
        }
        manager.sync_async_state();
        assert!(late_stop_c.load(Ordering::Acquire));

        // Focus loss while pending followed by return never auto-rearms.
        let focus_grant = CaptureGrant::new(scope.clone(), Instant::now());
        let (late_ring_d, late_stop_d) = make_synthetic_ring(&manager, &focus_grant);
        let focus_result = Arc::new(Mutex::new(None));
        manager.observed = Some((scope.clone(), Instant::now()));
        manager.capture_scope = Some(scope.clone());
        manager.consent = Some(focus_grant.clone());
        manager.readback_scope = Some((scope.clone(), RecordingMode::Background));
        manager.background_armed = true;
        manager.pending_ring = Some(PendingRing {
            scope: scope.clone(),
            deadline: Instant::now() + RING_START_TIMEOUT,
            cancelled: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(true)),
            result: Arc::clone(&focus_result),
            worker: None,
        });
        manager.observe_running_scope(None);
        assert!(!focus_grant.valid() && !manager.background_armed && manager.pending_ring.is_none());
        assert!(!publish_pending_ring_result(
            &AtomicBool::new(false),
            &focus_grant,
            Instant::now() + RING_START_TIMEOUT,
            Instant::now(),
            &focus_result,
            Ok(late_ring_d),
        ));
        assert!(late_stop_d.load(Ordering::Acquire));
        manager.observe_running_scope(Some(scope.clone()));
        manager.sync_async_state();
        assert!(manager.ring.is_none() && !manager.background_armed && manager.capture_scope.is_none());
    }

    #[test]
    fn w52_ring_ledger_keeps_first_failure_in_its_own_source_only() {
        let a = ReplayLedger::new(PathBuf::from("synthetic-old"), "old_".into());
        let b = ReplayLedger::new(PathBuf::from("synthetic-new"), "new_".into());
        a.fail("Game audio recording failed");
        a.fail("Replay stopped: storage quota or segment integrity error");
        a.finish();
        assert_eq!(a.failure_reason(), Some("Game audio recording failed"));
        assert_eq!(b.failure_reason(), None);
        b.stop_source();
        b.finish();
        assert_eq!(b.failure_reason(), None);
    }

    #[test]
    fn w52_save_job_readback_and_cancel_reject_wrong_scope_jobs_and_lock_contention() {
        let (mut manager, scope) = fixture();
        let p = PublicationPermit::new().for_managed_save();
        let other = PublicationPermit::new().for_managed_save();
        let (release, pending) = std::sync::mpsc::channel();
        let managed = p.4.as_ref().unwrap();
        managed.attach_worker(std::thread::spawn(move || { let _ = pending.recv(); }));
        managed.advances_to(SaveJobPhase::WritingClip);
        {
            let mut jobs = manager.async_save.lock().unwrap();
            jobs.scoped_pending.insert(3, scope.clone());
            jobs.scoped_pending.insert(4, scope.clone());
            jobs.save_permits.insert(3, p.clone());
            jobs.save_permits.insert(4, other.clone());
            assert_eq!(manager.try_qam_save_job_phase(&scope, 3), None);
            assert_eq!(manager.try_recording_save_phase(&scope, 3), None);
            assert!(!manager.try_cancel_qam_save_job(&scope, 3));
        }
        assert_eq!(manager.try_qam_save_job_phase(&scope, 3), Some(SaveJobPhase::WritingClip));
        for wrong in [
            RecordingScope { account: scope.account + 1, ..scope.clone() },
            RecordingScope { app_id: scope.app_id + 1, ..scope.clone() },
            RecordingScope { session: scope.session + 1, ..scope.clone() },
            RecordingScope { output: "replacement".into(), ..scope.clone() },
        ] {
            assert_eq!(manager.try_qam_save_job_phase(&wrong, 3), None);
            assert!(!manager.try_cancel_qam_save_job(&wrong, 3));
        }
        assert!(!manager.try_cancel_qam_save_job(&scope, 0));
        assert!(!manager.try_cancel_qam_save_job(&scope, 4)); // never attached to a real worker
        manager.observed = Some((scope.clone(), Instant::now() - Duration::from_secs(2)));
        assert_eq!(manager.try_recording_save_phase(&scope, 3), Some(SaveJobPhase::WritingClip));
        assert_eq!(manager.try_recording_save_phase(&scope, 4), None); // no real worker
        assert_eq!(manager.try_recording_save_phase(&scope, 5), None); // no admitted job
        assert_eq!(manager.try_recording_save_phase(
            &RecordingScope { output: "different".into(), ..scope.clone() }, 3), None);
        assert_eq!(manager.try_qam_save_job_phase(&scope, 3), None);
        assert!(!manager.try_cancel_qam_save_job(&scope, 3));
        manager.observed = Some((scope.clone(), Instant::now()));
        assert!(manager.try_cancel_qam_save_job(&scope, 3));
        assert_eq!(manager.try_qam_save_job_phase(&scope, 3), Some(SaveJobPhase::Cancelling));
        assert!(!manager.try_cancel_qam_save_job(&scope, 3));
        assert!(other.valid());
        release.send(()).unwrap();
    }

    #[test]
    fn w52_qam_save_cancel_real_cas_and_worker_exit_retire_only_that_ui_job() {
        use crate::app::client_lifecycle::{RecordingUiLifecycle, RecordingSaveFailure,
            RecentRecordingState, identity};
        let (mut manager, scope) = fixture();
        let launch = identity(&scope);
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(scope.account),8,Some(launch));
        ui.observe(&scope);
        ui.record_recent_admission(scope.clone(),61,false);
        let permit = PublicationPermit::new().for_managed_save();
        let other = PublicationPermit::new().for_managed_save();
        let (release, waiting) = std::sync::mpsc::channel();
        let worker = permit.4.as_ref().unwrap();
        worker.attach_worker(std::thread::spawn(move || { let _ = waiting.recv(); }));
        worker.advances_to(SaveJobPhase::WritingClip);
        {
            let mut jobs = manager.async_save.lock().unwrap();
            jobs.in_flight = 2;
            jobs.scoped_pending.insert(61,scope.clone());
            jobs.save_permits.insert(61,permit.clone());
            jobs.scoped_pending.insert(62,scope.clone());
            jobs.save_permits.insert(62,other.clone());
        }
        assert_eq!(manager.try_qam_save_job_phase(&scope,61),Some(SaveJobPhase::WritingClip));
        assert!(!ui.request_qam_save_cancel(launch,8,&scope,62,
            || panic!("replacement job must not cross the frontend")));
        assert!(ui.request_qam_save_cancel(launch,8,&scope,61,
            || manager.try_cancel_qam_save_job(&scope,61)));
        assert_eq!(manager.try_qam_save_job_phase(&scope,61),Some(SaveJobPhase::Cancelling));
        assert_eq!(ui.recent_state(Some(launch)),Some(RecentRecordingState::Saving));
        assert!(other.valid()); // other worker untouched
        assert_eq!(permit.publish(|| panic!("cancel won the publication claim")),Err::<(),_>("Recording publication authorization revoked"));
        record_scoped_save_receipt(&manager.async_save,61,Some(scope.app_id),None,Some(scope.clone()),
            Err("Recording produced no video data"),None,None);
        assert!(manager.save_receipt(&scope,61).is_none());
        assert!(manager.take_completed_save_receipt().is_none()); // original worker still held
        assert_eq!(ui.pending_qam_save(launch,8),Some((&scope,61,true)));
        release.send(()).unwrap();
        let deadline = Instant::now()+Duration::from_secs(5);
        while !worker.worker_exited() {
            assert!(Instant::now() < deadline,"in-memory worker did not exit");
            std::thread::yield_now();
        }
        let receipt = manager.take_completed_save_receipt().unwrap();
        assert_eq!(receipt.job_id,61);
        assert_eq!(receipt.result,Err(SAVE_JOB_CANCELLED));
        let now = Instant::now();
        let reason = RecordingSaveFailure::from_receipt_error(receipt.result.unwrap_err());
        assert_eq!(reason,RecordingSaveFailure::Cancelled);
        assert!(ui.record_recent_terminal(&scope,61,Err(reason),now));
        assert_eq!(ui.recent_state_at(Some(launch),now),Some(RecentRecordingState::Failed { reason }));
        assert!(ui.pending_qam_save(launch,8).is_none());
        assert!(other.valid());
        assert!(manager.take_completed_save_receipt().is_none());
    }

    #[test]
    fn w33_qam_readback_requires_each_identity_dimension_and_unexpired_evidence() {
        let (mut manager, scope) = fixture();
        assert_eq!(manager.try_qam_readback(&scope), Some((RecordingState::Idle, Ok(()))));
        for other in [
            RecordingScope { account: 8, ..scope.clone() },
            RecordingScope { app_id: 43, ..scope.clone() },
            RecordingScope { session: 10, ..scope.clone() },
            RecordingScope { output: "foreign".into(), ..scope.clone() },
            RecordingScope { account: 0, ..scope.clone() },
        ] {
            assert_eq!(manager.try_qam_readback(&other), None, "{other:?}");
        }
        manager.observed = Some((scope.clone(), Instant::now() - Duration::from_secs(2)));
        assert_eq!(manager.try_qam_readback(&scope), None);
    }

    #[test]
    fn w33_qam_readback_uses_only_fresh_cached_capacity_or_explicit_override() {
        let (mut manager, scope) = fixture();
        let caps = manager.backend_override.take().unwrap();
        let now = Instant::now();
        let probe = Mutex::new(ProbeCell { pending: true, ..ProbeCell::default() });
        assert_eq!(manager.try_qam_readback_with_probe(&scope, None), None);
        assert_eq!(manager.try_qam_readback_with_probe(&scope, Some(&probe)), None);
        assert!(probe.lock().unwrap().pending);
        assert!(probe.lock().unwrap().checked.is_none());

        probe.lock().unwrap().finish(now, Err("synthetic provider refused"));
        assert_eq!(
            manager.try_qam_readback_with_probe(&scope, Some(&probe)),
            Some((RecordingState::Idle, Err("synthetic provider refused"))),
        );
        probe.lock().unwrap().finish(now, Ok(BackendDiscovery {
            caps: BackendCaps {
                unavailable_reason: BackendUnavailableReason::MissingPipeWirePlugin,
                ..BackendCaps::default()
            },
            ..BackendDiscovery::default()
        }));
        assert_eq!(
            manager.try_qam_readback_with_probe(&scope, Some(&probe)),
            Some((RecordingState::Idle, Err("Recording unavailable: GStreamer pipewiresrc plugin not installed"))),
        );
        probe.lock().unwrap().finish(now, Ok(BackendDiscovery {
            caps: caps.clone(),
            ..BackendDiscovery::default()
        }));
        assert_eq!(manager.try_qam_readback_with_probe(&scope, Some(&probe)), Some((RecordingState::Idle, Ok(()))));
        probe.lock().unwrap().checked.as_mut().unwrap().0 = now - Duration::from_secs(60);
        assert_eq!(manager.try_qam_readback_with_probe(&scope, Some(&probe)), None);
        manager.backend_override = Some(caps);
        assert_eq!(manager.try_qam_readback_with_probe(&scope, Some(&probe)), Some((RecordingState::Idle, Ok(()))));
    }

    #[test]
    fn w53_recording_properties_explains_fresh_backend_failure_without_arming_review() {
        use crate::bigpicture::settings::recording_property_input::{
            recording_property_backend_failure as failure, recording_property_idle_backend as idle,
            recording_property_scope_target, recording_property_unknown, RecordingPropertyInput, RecordingPropertyRows,
        };
        use crate::bigpicture::BigPicture;
        use crate::app::client_lifecycle::RecentRecordingState;
        const REASON: &str = "Recording unavailable: GStreamer pipewiresrc plugin not installed";
        let (mut manager, scope) = fixture();
        let healthy = manager.backend_override.take().unwrap();
        let missing = BackendCaps {
            unavailable_reason: BackendUnavailableReason::MissingPipeWirePlugin,
            ..BackendCaps::default()
        };
        let probe = Mutex::new(ProbeCell::default());
        manager.backend_override = Some(missing.clone());
        let mut ctl = recording_property_unknown();
        ctl.mode = RecordingMode::Manual;
        ctl.app_id = Some(scope.app_id);
        ctl.state = manager.try_state_for_scope(&scope);
        ctl.can_review = manager.recording_review_ready();
        assert!(!ctl.can_review);
        assert_eq!(ctl.state, Some(RecordingState::Idle));
        let mut lifecycle = crate::app::client_lifecycle::RecordingUiLifecycle::default();
        let launch = Some((scope.account, scope.app_id, scope.session));
        lifecycle.bind_session(Some(scope.account), 3, launch);
        lifecycle.observe(&scope);
        assert_eq!(recording_property_scope_target(&lifecycle, launch, 3, ctl.app_id), Some(&scope));
        assert!(recording_property_scope_target(&lifecycle, launch, 4, ctl.app_id).is_none());
        assert!(recording_property_scope_target(&lifecycle, None, 3, ctl.app_id).is_none());
        assert!(recording_property_scope_target(&lifecycle,
            Some((scope.account, scope.app_id, scope.session + 1)), 3, ctl.app_id).is_none());
        manager.backend_override = None;
        let project = |manager: &RecordingManager, ctl: &crate::bigpicture::RecordingControlSnapshot,
                       scope: &RecordingScope, probe: &Mutex<ProbeCell>| {
            failure(manager.config().mode, ctl, scope, manager.running_scope().as_ref(),
                || manager.try_qam_readback_with_probe(scope, Some(probe)))
        };
        assert_eq!(project(&manager, &ctl, &scope, &probe), None);
        probe.lock().unwrap().finish(Instant::now(), Ok(BackendDiscovery {
            caps: missing,
            ..BackendDiscovery::default()
        }));
        let reason = project(&manager, &ctl, &scope, &probe);
        assert_eq!(reason, Some(REASON));
        assert_eq!(idle(true, false, &ctl, reason), (Some(REASON), false));
        assert_eq!(RecordingPropertyInput { current: true, can_review: idle(true, false, &ctl, reason).1,
            ..Default::default() }.rows(), RecordingPropertyRows::None);
        for other in [
            RecordingScope { account: scope.account + 1, ..scope.clone() },
            RecordingScope { app_id: scope.app_id + 1, ..scope.clone() },
            RecordingScope { session: scope.session + 1, ..scope.clone() },
            RecordingScope { output: "replacement".into(), ..scope.clone() },
        ] {
            assert_eq!(failure(RecordingMode::Manual, &ctl, &other, Some(&scope),
                || panic!("foreign scope must not read cache")), None);
        }
        assert_eq!(failure(RecordingMode::Off, &ctl, &scope, Some(&scope),
            || panic!("master Off must not read cache")), None);
        ctl.mode = RecordingMode::Off;
        assert_eq!(project(&manager, &ctl, &scope, &probe), None);
        ctl.mode = RecordingMode::Manual;
        assert_eq!(idle(false, false, &ctl, reason), (None, false));
        assert_eq!(idle(true, true, &ctl, reason), (None, false));
        ctl.recent = Some(RecentRecordingState::Saving);
        assert_eq!(project(&manager, &ctl, &scope, &probe), None);
        ctl.recent = None;
        ctl.reviewing = true;
        assert_eq!(project(&manager, &ctl, &scope, &probe), None);
        ctl.reviewing = false;
        ctl.state = Some(RecordingState::Saving);
        assert_eq!(project(&manager, &ctl, &scope, &probe), None);
        ctl.state = Some(RecordingState::Idle);
        assert_eq!(failure(RecordingMode::Manual, &ctl, &scope, Some(&scope),
            || Some((RecordingState::Saving, Err(REASON)))), None);
        manager.observed = Some((scope.clone(), Instant::now() - Duration::from_secs(2)));
        assert_eq!(project(&manager, &ctl, &scope, &probe), None);
        manager.observed = Some((scope.clone(), Instant::now()));
        probe.lock().unwrap().checked.as_mut().unwrap().0 = Instant::now() - Duration::from_secs(60);
        assert_eq!(project(&manager, &ctl, &scope, &probe), None);

        // Paint the actual Properties manage card status, using the same
        // language-safe reason mapper as capture_unavailable_label, without
        // modifying process-wide locale during parallel tests.
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            for scale in [1.0_f32, 1.5] {
                for mode in [RecordingMode::Manual, RecordingMode::Background] {
                    manager.config.mode = mode;
                    ctl.mode = mode;
                    manager.observed = Some((scope.clone(), Instant::now()));
                    probe.lock().unwrap().finish(Instant::now(), Ok(BackendDiscovery {
                        caps: BackendCaps {
                            unavailable_reason: BackendUnavailableReason::MissingPipeWirePlugin,
                            ..BackendCaps::default()
                        },
                        ..BackendDiscovery::default()
                    }));
                    let (reason, review) = idle(true, false, &ctl, project(&manager, &ctl, &scope, &probe));
                    assert_eq!((reason, review), (Some(REASON), false));
                    let label = capture_reason_for_language(reason.unwrap(), CaptureStatusKind::Unavailable, lang);
                    assert_eq!(label, i18n::tr_for_language(lang, REASON));
                    assert_ne!(label, REASON);
                    let mut painted = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 540.))),
                        ..Default::default()
                    }, |ui| {
                        let card = BigPicture::measure_recording_manage_card(
                            ui.painter(), egui::pos2(0., 0.), 610., scale, 96. * scale,
                            i18n::tr_for_language(lang, "Game Recording"), label,
                            i18n::tr_for_language(lang, "Existing recordings remain on this device."),
                            i18n::tr_for_language(lang, "Manage Game Recording"),
                            egui::FontId::proportional(16. * scale), egui::FontId::proportional(14. * scale));
                        let full = !card.status.elided;
                        let rect = crate::bigpicture::paint::line_galley(ui.painter(), card.status_at,
                            egui::Align2::LEFT_TOP, label, card.status, egui::Color32::WHITE);
                        painted = Some((full, card.card.contains_rect(rect),
                            !card.button.intersects(rect)));
                    });
                    textures.with_frame(&mut out, |frame, output| {
                        assert_eq!(painted, Some((true, true, true)));
                        assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                        assert!(output.shapes.iter().any(|s| matches!(&s.shape,
                            egui::Shape::Text(t) if t.galley.job.text == label)));
                    });
                }
            }
        }
        probe.lock().unwrap().finish(Instant::now(), Ok(BackendDiscovery {
            caps: healthy.clone(), ..BackendDiscovery::default()
        }));
        manager.backend_override = Some(healthy);
        manager.observed = Some((scope.clone(), Instant::now()));
        ctl.can_review = manager.recording_review_ready();
        assert!(ctl.can_review);
        let reason = project(&manager, &ctl, &scope, &probe);
        assert_eq!(idle(true, false, &ctl, reason), (None, true));
        assert_eq!(RecordingPropertyInput { current: true, can_review: ctl.can_review,
            ..Default::default() }.rows(), RecordingPropertyRows::Review);
        assert!(manager.capture_scope.is_none());
        assert!(manager.consent.is_none());
    }

    #[test]
    fn w33_qam_readback_returns_before_save_or_probe_lock_is_released() {
        for hold_probe in [false, true] {
            let (mut manager, scope) = fixture();
            let save = Arc::clone(&manager.async_save);
            let probe = Arc::new(Mutex::new(ProbeCell::default()));
            if hold_probe {
                let caps = manager.backend_override.take().unwrap();
                probe.lock().unwrap().finish(Instant::now(), Ok(BackendDiscovery { caps, ..BackendDiscovery::default() }));
            }
            let save_guard = (!hold_probe).then(|| save.lock().unwrap());
            let probe_guard = hold_probe.then(|| probe.lock().unwrap());
            let worker_probe = Arc::clone(&probe);
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                manager.observed = Some((scope.clone(), Instant::now()));
                tx.send(manager.try_qam_readback_with_probe(&scope, Some(worker_probe.as_ref()))).unwrap();
            });
            let result = rx.recv_timeout(Duration::from_secs(2));
            drop(save_guard);
            drop(probe_guard);
            worker.join().unwrap();
            assert_eq!(result, Ok(None), "hold_probe={hold_probe}");
        }
    }

    #[test]
    fn w33_qam_readback_rejects_poisoned_save_and_cache() {
        fn poison<T>(mutex: &Mutex<T>) {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = mutex.lock().unwrap();
                panic!("synthetic poison");
            }));
            assert!(result.is_err());
        }

        let (mut manager, scope) = fixture();
        let caps = manager.backend_override.take().unwrap();
        let probe = Mutex::new(ProbeCell::default());
        probe.lock().unwrap().finish(Instant::now(), Ok(BackendDiscovery { caps: caps.clone(), ..BackendDiscovery::default() }));
        poison(&probe);
        assert_eq!(manager.try_qam_readback_with_probe(&scope, Some(&probe)), None);
        manager.backend_override = Some(caps);
        poison(manager.async_save.as_ref());
        assert_eq!(manager.try_qam_readback(&scope), None);
    }

    #[test]
    fn w33_qam_readback_projects_concurrent_save_and_failure_without_consuming_jobs() {
        let (mut manager, scope) = fixture();
        let foreign = RecordingScope { session: scope.session + 1, ..scope.clone() };
        let permit = PublicationPermit::new();
        {
            let mut save = manager.async_save.lock().unwrap();
            save.in_flight = 1;
            save.scoped_pending.insert(101, foreign.clone());
        }
        assert_eq!(manager.try_qam_readback(&scope), Some((RecordingState::Idle, Ok(()))));
        {
            let mut save = manager.async_save.lock().unwrap();
            save.in_flight += 1;
            save.scoped_pending.insert(102, scope.clone());
            save.save_permits.insert(102, permit.clone());
        }
        for _ in 0..2 {
            assert_eq!(manager.try_qam_readback(&scope), Some((RecordingState::Saving, Ok(()))));
            assert_eq!(manager.try_qam_readback(&foreign), None);
        }
        assert!(permit.valid());
        {
            let mut save = manager.async_save.lock().unwrap();
            assert_eq!(save.scoped_pending.get(&102), Some(&scope));
            assert_eq!(save.scoped_pending.get(&101), Some(&foreign));
            save.in_flight -= 1;
            save.scoped_pending.remove(&102);
        }
        manager.start_failure = Some((scope.clone(), "synthetic capture failed"));
        assert_eq!(
            manager.try_qam_readback(&scope),
            Some((RecordingState::Unavailable { reason: "synthetic capture failed" }, Ok(()))),
        );
        assert!(manager.consent.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w33_qam_readback_preserves_only_the_exact_covered_job_and_revocation() {
        let (mut manager, scope) = fixture();
        let deadline = Instant::now() + Duration::from_secs(5);
        let permit = PublicationPermit::through(Some(deadline));
        manager.observed = None;
        manager.covered = Some(CoveredRecordingScope {
            scope: scope.clone(),
            expires: deadline,
            background_replay: true,
        });
        {
            let mut save = manager.async_save.lock().unwrap();
            save.in_flight = 1;
            save.scoped_pending.insert(103, scope.clone());
            save.save_permits.insert(103, permit.clone());
        }
        let wrong = RecordingScope { output: "other".into(), ..scope.clone() };
        assert_eq!(manager.try_qam_readback(&wrong), None);
        assert_eq!(manager.try_qam_readback(&scope), Some((RecordingState::Saving, Ok(()))));
        assert!(manager.capture_scope.is_none());
        assert!(permit.valid());
        manager.covered.as_mut().unwrap().expires = Instant::now();
        assert_eq!(manager.try_qam_readback(&scope), None);
        manager.clear_sealed_replay();
        assert!(!permit.valid());
        assert_eq!(manager.try_qam_readback(&scope), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w33_qam_readback_distinguishes_healthy_native_fixture_from_a_revoked_lease() {
        let (mut manager, scope) = fixture();
        manager.capture_scope = Some(scope.clone());
        manager.consent = Some(CaptureGrant::new(scope.clone(), Instant::now()));
        manager.state = RecordingState::Recording { started_unix_secs: 12, app_id: Some(scope.app_id) };
        *manager.child.lock().unwrap() = Some(Capture::FrozenFixture);
        assert_eq!(
            manager.try_qam_readback(&scope),
            Some((RecordingState::Recording { started_unix_secs: 12, app_id: Some(scope.app_id) }, Ok(()))),
        );
        manager.consent.as_ref().unwrap().revoke();
        assert_eq!(manager.try_qam_readback(&scope), None);
        assert!(manager.consent.as_ref().is_some_and(|grant| !grant.valid()));
    }
}

#[cfg(test)]
mod w16_recording_readback_fixtures {
    use super::*;

    #[test]
    fn publication_stamp_returns_the_recorded_identity() {
        let stamp = TrimSourceStamp {
            len: 257,
            modified: UNIX_EPOCH + Duration::from_secs(13),
            #[cfg(unix)]
            unix: (1, 2, 3, 4),
        };
        let receipt = RecordingAssetReceipt {
            scope: RecordingScope {
                account: 7,
                app_id: 42,
                session: 3,
                output: "synthetic-output".to_owned(),
            },
            job_id: 9,
            path: PathBuf::from("synthetic-receipt.mp4"),
            duration_ms: 1000,
            container: RecordingAssetContainer::Mp4,
            sha256: "a".repeat(64),
            stamp,
        };

        assert_eq!(receipt.publication_stamp(), stamp);
    }

    #[test]
    fn closed_tail_reports_zero_seven_thirty_and_does_not_bridge_a_gap() {
        fn segment(seq:u64,start_ms:u64,end_ms:u64)->ClosedReplaySegment {
            ClosedReplaySegment { seq,start_ms,end_ms,path:PathBuf::from("fixture.ts"),
                stamp:TrimSourceStamp { len:1,modified:UNIX_EPOCH,#[cfg(unix)] unix:(0,0,0,0) },
                closed_at:Instant::now() }
        }
        let mut state=ReplayLedgerState::default();
        assert_eq!(current_closed_replay_ms(&state),0);
        state.latest_ms=9500;
        state.last_end=Some(7000);
        state.closed.push_back(segment(1,0,7000));
        assert_eq!(current_closed_replay_ms(&state),7000);
        state.latest_ms=37_000;
        state.last_end=Some(37_000);
        state.closed.push_back(segment(2,7000,37_000));
        assert_eq!(current_closed_replay_ms(&state),30_000);
        state.latest_ms=43_000;
        state.last_end=Some(43_000);
        state.closed.push_back(segment(4,42_000,43_000));
        assert_eq!(current_closed_replay_ms(&state),1000);
    }

    #[test]
    fn capability_is_bound_to_current_identity_and_never_blocks_if_busy() {
        let temp=tempfile::tempdir().unwrap();
        let mut manager=RecordingManager::new_for_test(temp.path().join("settings.json"),
            temp.path().join("captures"),BackendCaps::default());
        let scope=RecordingScope { account:7,app_id:42,session:9,output:"OUT".into() };
        manager.config.mode=RecordingMode::Manual;
        manager.observed=Some((scope.clone(),Instant::now()));
        manager.readback_scope=Some((scope.clone(),RecordingMode::Manual));
        manager.start_failure=Some((scope.clone(),"fixture start failed"));
        let actual=manager.scope_capability_readback(&scope).unwrap();
        assert_eq!(actual.phase,RecordingReadbackPhase::Failed { reason:"fixture start failed" });
        assert_eq!(actual.sealed_replay_ms,None);
        assert_eq!(manager.healthy_scope_readback(&scope),Some(false));
        let other=RecordingScope { output:"OTHER".into(),..scope.clone() };
        assert_eq!(manager.healthy_scope_readback(&other),None);
        {
            let _busy=manager.async_save.lock().unwrap();
            assert_eq!(manager.healthy_scope_readback(&scope),None);
        }
        manager.observed=Some((scope.clone(),Instant::now()-std::time::Duration::from_secs(1)));
        assert_eq!(manager.healthy_scope_readback(&scope),None);
    }

    #[cfg(target_os="linux")]
    #[test]
    fn an_already_revoked_worker_cannot_scan_or_check_publication() {
        let temp=tempfile::tempdir().unwrap();
        let path=temp.path().join("never-opened.mp4");
        let cancelled=AtomicBool::new(true);
        let scope=RecordingScope { account:7,app_id:42,session:9,output:"OUT".into() };
        let stamp=TrimSourceStamp { len:1,modified:UNIX_EPOCH,unix:(0,0,0,0) };
        let permit=PublicationPermit::new();
        assert!(trim_source_receipt(temp.path(),7,&path,stamp,&cancelled,&permit).is_none());
        cancelled.store(false,Ordering::Release);
        let expired=PublicationPermit::through(Some(Instant::now()));
        assert!(trim_source_receipt(temp.path(),7,&path,stamp,&cancelled,&expired).is_none());
        cancelled.store(true,Ordering::Release);
        assert!(checked_trim_publication(temp.path(),&scope,9,&path,&cancelled).is_none());
    }
}

#[cfg(test)]
#[test]
fn w52_covered_replay_retry_requires_exact_retained_source_and_admission_budget() {
    let now = Instant::now();
    let expires = now + Duration::from_secs(15);
    let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "fixture".into() };
    let make_ticket = || Arc::new(ReplayReadTicket {
        source: std::sync::Weak::new(), begin: 0, end: 30_000,
        pending_audio_generation:None,deadline: OnceLock::from(expires), seal: Mutex::new(None),
    });
    let ticket = make_ticket();
    let replacement = make_ticket();
    let witness = |scope: RecordingScope, expires, ticket: &Arc<ReplayReadTicket>| {
        CoveredReplaySourceWitness::retained(&scope, expires, Some(ticket)).unwrap()
    };
    let original = witness(scope.clone(), expires, &ticket);
    assert!(original.same_source(&witness(scope.clone(), expires, &ticket)));
    assert!(!original.same_source(&witness(scope.clone(), expires, &replacement)));
    let mut other = scope.clone(); other.session += 1;
    assert!(!original.same_source(&witness(other, expires, &ticket)));
    assert!(!original.same_source(&witness(scope.clone(), expires + Duration::from_secs(1), &ticket)));
    let permit = PublicationPermit::new();
    let mut status = AsyncSaveStatus { in_flight: 2, ..Default::default() };
    assert_eq!(status.check_replay_admission(&scope, &ticket, &permit), Err("Replay save is busy"));
    assert!(status.replay_reads.is_empty() && status.scoped_pending.is_empty());
    // A still-retained source is positive evidence even if preparation was
    // refused; an absent source after handoff is never retriable, including
    // a worker which retains the ticket alive but later returns Err.
    let mut retained = Some(ticket.clone());
    assert!(original.same_source(&CoveredReplaySourceWitness::retained(
        &scope, expires, retained.as_ref()).unwrap()));
    status.in_flight = 1;
    assert_eq!(status.check_replay_admission(&scope, &ticket, &permit), Ok(()));
    let _handed_off = retained.take().unwrap();
    assert!(CoveredReplaySourceWitness::retained(&scope, expires, retained.as_ref()).is_none());
    status.replay_reads.insert(9, ticket.clone());
    status.scoped_pending.insert(9, scope.clone());
    assert_eq!(status.check_replay_admission(&scope, &ticket, &permit), Err(REPLAY_SEGMENT_REQUESTED));
    status.replay_reads.clear();
    status.scoped_pending.clear();
    permit.revoke();
    assert_eq!(status.check_replay_admission(&scope, &ticket, &permit), Err("Recording publication authorization revoked"));
}

#[cfg(test)]
mod m28o_replay_stop_disk_tests {
    use super::*;

    fn scope(session: u64) -> RecordingScope {
        RecordingScope {
            account: 7,
            app_id: 42,
            session,
            output: "synthetic-output".into(),
        }
    }

    fn native_caps() -> BackendCaps {
        BackendCaps {
            recorder: Some(RecorderBackend::NativeGameCaptureFfmpeg {
                ffmpeg: PathBuf::from("synthetic-ffmpeg"),
                encoder: VideoEncoder::X264,
            }),
            ffmpeg: Some(PathBuf::from("synthetic-ffmpeg")),
            unavailable_reason: BackendUnavailableReason::Generic,
        }
    }

    fn memory_segment(seq: u64, start_ms: u64, end_ms: u64, closed_at: Instant) -> ClosedReplaySegment {
        ClosedReplaySegment {
            seq,
            start_ms,
            end_ms,
            closed_at,
            path: PathBuf::from(format!("ring_777_{seq:06}.ts")),
            stamp: TrimSourceStamp {
                len: 128,
                modified: UNIX_EPOCH,
                #[cfg(unix)]
                unix: (1, seq + 10, 2, 0),
            },
        }
    }

    #[test]
    fn m28o_cancelled_or_unclaimed_managed_save_never_reports_success_or_reopens_permit() {
        let owner = scope(3);
        let path = PathBuf::from("synthetic-replay.mp4");
        let now = Instant::now();

        // 1. Cancelled managed save receiving Ok(Some(path)) or Ok(None) must
        // NEVER be reported as success, must wait on worker exit, and must
        // keep permit.valid() false even after SaveJobPhase::Finished.
        for (job_id, incoming) in [
            (201, Ok(Some(path.clone()))),
            (202, Ok(None)),
        ] {
            let permit = PublicationPermit::new().for_managed_save();
            let (release, wait) = std::sync::mpsc::channel();
            let control = Arc::clone(permit.4.as_ref().unwrap());
            control.attach_worker(std::thread::spawn(move || { let _ = wait.recv(); }));
            control.advances_to(SaveJobPhase::WritingClip);
            assert!(permit.try_cancel_save_job());
            assert!(!permit.valid());
            assert!(!permit.carry_through_cover(now, now + Duration::from_secs(5)));

            let mut jobs = AsyncSaveStatus { in_flight: 1, ..Default::default() };
            jobs.scoped_pending.insert(job_id, owner.clone());
            jobs.save_permits.insert(job_id, permit.clone());
            let shared = Mutex::new(jobs);

            record_scoped_save_receipt(
                &shared,
                job_id,
                Some(owner.app_id),
                Some(path.clone()),
                Some(owner.clone()),
                incoming,
                Some(30_000),
                Some(PathBuf::from("synthetic-recovery")),
            );
            {
                let status = shared.lock().unwrap();
                let receipt = &status.completed[&job_id];
                assert_eq!(receipt.result, Err(SAVE_JOB_CANCELLED));
                assert_eq!(receipt.duration_ms, None);
                assert_eq!(receipt.recovery_path, None);
                assert_eq!(status.last_completed_clip, None);
                assert!(!status.delivery_ready(job_id));
            }
            assert_eq!(control.phase(), SaveJobPhase::Finished);
            assert!(!permit.valid());
            assert!(permit.publish(|| Ok(())).is_err());
            assert!(!permit.carry_through_cover(now, now + Duration::from_secs(5)));

            release.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !control.worker_exited() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(shared.lock().unwrap().delivery_ready(job_id));
        }

        // 2. Unclaimed managed save (still in WritingClip) receiving Ok(Some(path))
        // without claim_publication() cannot report success.
        let unclaimed = PublicationPermit::new().for_managed_save();
        unclaimed.4.as_ref().unwrap().advances_to(SaveJobPhase::WritingClip);
        let mut jobs = AsyncSaveStatus { in_flight: 1, ..Default::default() };
        jobs.scoped_pending.insert(203, owner.clone());
        jobs.save_permits.insert(203, unclaimed.clone());
        let shared = Mutex::new(jobs);
        record_scoped_save_receipt(
            &shared,
            203,
            Some(owner.app_id),
            Some(path.clone()),
            Some(owner.clone()),
            Ok(Some(path.clone())),
            Some(12_000),
            None,
        );
        {
            let status = shared.lock().unwrap();
            assert_eq!(
                status.completed[&203].result,
                Err("Recording publication authorization revoked")
            );
            assert_eq!(status.completed[&203].duration_ms, None);
            assert_eq!(status.last_completed_clip, None);
        }
        assert!(!unclaimed.valid());

        // 3. Claimed managed save (Publishing) receiving Ok(Some(path)) succeeds.
        let claimed = PublicationPermit::new().for_managed_save();
        claimed.4.as_ref().unwrap().advances_to(SaveJobPhase::WaitingToPublish);
        assert_eq!(claimed.publish(|| Ok(())), Ok(()));
        let mut jobs = AsyncSaveStatus { in_flight: 1, ..Default::default() };
        jobs.scoped_pending.insert(204, owner.clone());
        jobs.save_permits.insert(204, claimed);
        let shared = Mutex::new(jobs);
        record_scoped_save_receipt(
            &shared,
            204,
            Some(owner.app_id),
            Some(path.clone()),
            Some(owner.clone()),
            Ok(Some(path.clone())),
            Some(12_000),
            None,
        );
        {
            let status = shared.lock().unwrap();
            assert_eq!(status.completed[&204].result, Ok(path.clone()));
            assert_eq!(status.completed[&204].duration_ms, Some(12_000));
            assert_eq!(status.last_completed_clip, Some(path));
        }

        // 4. Cancelled save hitting a proven disk/quota error preserves that
        // storage error and never reports success.
        for (job_id, reason) in [
            (205, RECORDING_VOLUME_FULL),
            (206, RECORDING_FILESYSTEM_QUOTA),
            (207, "Recording storage limit reached"),
        ] {
            let permit = PublicationPermit::new().for_managed_save();
            permit.4.as_ref().unwrap().attach_worker(std::thread::spawn(|| {}));
            assert!(permit.try_cancel_save_job());
            let mut jobs = AsyncSaveStatus { in_flight: 1, ..Default::default() };
            jobs.scoped_pending.insert(job_id, owner.clone());
            jobs.save_permits.insert(job_id, permit.clone());
            let shared = Mutex::new(jobs);
            record_scoped_save_receipt(
                &shared,
                job_id,
                Some(owner.app_id),
                None,
                Some(owner.clone()),
                Err(reason),
                None,
                None,
            );
            let status = shared.lock().unwrap();
            assert_eq!(status.completed[&job_id].result, Err(reason));
            assert_eq!(status.last_completed_clip, None);
            assert!(!permit.valid());
        }
    }

    #[test]
    fn m28o_cancelled_save_stays_fenced_until_worker_exit_and_settles_to_idle() {
        let owner = scope(4);
        let mut mgr = RecordingManager::in_memory_for_test(
            RecordingConfig { mode: RecordingMode::Manual, ..Default::default() },
            native_caps(),
        );
        mgr.observe_running_scope(Some(owner.clone()));
        mgr.state = RecordingState::Saving;

        let permit = PublicationPermit::new().for_managed_save();
        let (release, wait) = std::sync::mpsc::channel();
        let control = Arc::clone(permit.4.as_ref().unwrap());
        control.attach_worker(std::thread::spawn(move || { let _ = wait.recv(); }));
        control.advances_to(SaveJobPhase::WritingClip);
        {
            let mut jobs = mgr.async_save.lock().unwrap();
            jobs.in_flight = 1;
            jobs.scoped_pending.insert(301, owner.clone());
            jobs.save_permits.insert(301, permit.clone());
        }

        assert!(mgr.try_cancel_qam_save_job(&owner, 301));
        record_scoped_save_receipt(
            &mgr.async_save,
            301,
            Some(owner.app_id),
            None,
            Some(owner.clone()),
            Err("Recording publication authorization revoked"),
            None,
            None,
        );

        // Worker has recorded its terminal receipt, but has not exited yet:
        // manager must stay fenced in Saving until exit + delivery.
        mgr.sync_async_state();
        assert!(mgr.is_saving());
        assert_eq!(mgr.state, RecordingState::Saving);
        assert_eq!(mgr.state(), RecordingState::Saving);
        assert_eq!(mgr.state_for_scope(&owner), RecordingState::Saving);
        assert_eq!(
            mgr.scope_capability_readback(&owner).unwrap().phase,
            RecordingReadbackPhase::Stopping
        );
        assert!(!mgr.recording_review_ready());
        assert_eq!(
            mgr.authorize_scope(&owner).err(),
            Some("Wait for the manual recording to finish saving")
        );
        assert_eq!(
            mgr.preflight_non_off_mode_change(RecordingMode::Manual, RecordingMode::Background, None),
            Err("Wait for the manual recording to finish saving")
        );
        assert!(mgr.take_completed_save_receipt().is_none());

        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !control.worker_exited() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }

        let receipt = mgr.take_completed_save_receipt().unwrap();
        assert_eq!(receipt.job_id, 301);
        assert_eq!(receipt.result, Err(SAVE_JOB_CANCELLED));
        assert_eq!(mgr.state, RecordingState::Idle);
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert!(!mgr.is_saving());
        assert!(mgr.recording_review_ready());
        mgr.observe_running_scope(Some(owner.clone()));
        assert!(mgr.authorize_scope(&owner).is_ok());
    }

    #[test]
    fn m28o_manual_revoked_stop_unreported_exit_and_mkv_path_no_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();
        let owner = scope(5);

        // 1. A revoked scoped manual close job still carries SaveJobControl so
        // an unreported worker exit cannot wedge RecordingState::Saving.
        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir.clone(),
            native_caps(),
        );
        mgr.config.mode = RecordingMode::Manual;
        mgr.observe_running_scope(Some(owner.clone()));
        mgr.state = RecordingState::Saving;

        let permit = PublicationPermit::new().for_managed_save();
        permit.revoke();
        let control = Arc::clone(permit.4.as_ref().unwrap());
        control.attach_worker(std::thread::spawn(|| {}));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !control.worker_exited() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        {
            let mut jobs = mgr.async_save.lock().unwrap();
            jobs.in_flight = 1;
            jobs.scoped_pending.insert(401, owner.clone());
            jobs.save_permits.insert(401, permit.clone());
        }
        assert!(!mgr.try_cancel_qam_save_job(&owner, 401));
        assert_eq!(mgr.try_recording_save_phase(&owner, 401), None);
        assert!(permit.publish(|| Ok(())).is_err());

        mgr.sync_async_state();
        assert_eq!(mgr.state, RecordingState::Idle);
        assert!(!mgr.is_saving());
        let settled = mgr.take_completed_save_receipt().unwrap();
        assert_eq!(settled.job_id, 401);
        assert_eq!(settled.result, Err("Recording save not confirmed"));
        mgr.observe_running_scope(Some(owner.clone()));
        assert!(mgr.authorize_scope(&owner).is_ok());

        // 2. Hard stop_and_save_with_permission(false) on a scoped manual
        // recording truly ends Recording -> Saving -> Idle without publishing
        // or overwriting an existing clip at the proposed destination.
        let existing = rec_dir.join("aurora_clip_42_1000_0.mp4");
        fs::write(&existing, b"existing-recording-untouched").unwrap();
        mgr.state = RecordingState::Recording {
            started_unix_secs: 1000,
            app_id: Some(owner.app_id),
        };
        mgr.active_output = Some(existing.clone());
        assert!(mgr.stop_and_save_with_permission(false).is_ok());
        assert!(mgr.capture_scope.is_none());
        assert!(mgr.consent.is_none());
        mgr.wait_for_save_for_test(Duration::from_secs(5));
        assert_eq!(mgr.state, RecordingState::Idle);
        assert!(!mgr.is_saving());
        let receipt = mgr.take_completed_save_receipt().unwrap();
        assert!(receipt.result.is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"existing-recording-untouched");

        // 3. unique_clip_path avoids colliding with a pre-existing MKV sibling.
        let probe_seq = CLIP_FILE_SEQ.load(Ordering::Relaxed);
        let preexisting_mkv = rec_dir.join(format!("aurora_clip_42_1700000099_{probe_seq}.mkv"));
        fs::write(&preexisting_mkv, b"keep-existing-mkv").unwrap();
        let chosen = unique_clip_path(&rec_dir, "aurora_clip", 42, 1_700_000_099);
        assert_ne!(chosen.with_extension("mkv"), preexisting_mkv);
        assert!(!chosen.with_extension("mkv").exists());
        assert_eq!(fs::read(&preexisting_mkv).unwrap(), b"keep-existing-mkv");
    }

    #[test]
    fn m28o_replay_disk_full_backend_exit_and_explicit_stop_adjacent_states() {
        let dir = tempfile::tempdir().unwrap();
        let owner = scope(6);
        let foreign = scope(7);
        let now = Instant::now();

        // Populate a 30s timeline (15 closed 2s fragments + live edge awaiting close).
        let source = Arc::new(ReplayLedger::new(dir.path().to_owned(), "ring_777_".into()));
        for i in 0..=305u64 {
            source.note_source_frame(now + Duration::from_millis(i * 100), 1_000_000 + i * 100_000_000).unwrap();
        }
        {
            let mut state = source.state.lock().unwrap();
            for seq in 0..15u64 {
                state.closed.push_back(memory_segment(seq, seq * 2000, (seq + 1) * 2000, now));
            }
            state.next_seq = 15;
            state.last_end = Some(30_000);
        }

        // Pending 30s cut waiting for segment 15 fails immediately on disk full
        // without corrupting earlier closed segments or allowing new admission.
        let pending = source.admit_at(30, now + Duration::from_millis(30_500)).unwrap();
        let prelink_claim = ReplaySegmentSave::claim(&source, 14).unwrap();
        source.fail(RECORDING_VOLUME_FULL);
        assert_eq!(pending.wait_closed().err(), Some(RECORDING_VOLUME_FULL));
        assert!(source.admit_at(30, now + Duration::from_millis(30_500)).is_err());

        // Pre-link failure releases segment ownership; post-link mark_linked()
        // locks that segment against duplicate publication.
        drop(prelink_claim);
        let mut linked_claim = ReplaySegmentSave::claim(&source, 14).unwrap();
        linked_claim.mark_linked();
        drop(linked_claim);
        assert_eq!(ReplaySegmentSave::claim(&source, 14).err(), Some(REPLAY_SEGMENT_REQUESTED));

        // Backend exit followed by explicit stop: first failure reason stays
        // intact, explicit stop revokes only this scope's replay permit.
        let backend_source = Arc::new(ReplayLedger::new(dir.path().to_owned(), "ring_778_".into()));
        for i in 0..=15u64 {
            backend_source.note_source_frame(now + Duration::from_millis(i * 100), 2_000_000 + i * 100_000_000).unwrap();
        }
        let open_cut = backend_source.admit_at(30, now + Duration::from_millis(1_500)).unwrap();
        let replay_ticket = open_cut.ticket.clone().unwrap();
        backend_source.fail("Recording process exited unexpectedly");
        backend_source.stop_source();
        backend_source.finish();
        assert_eq!(backend_source.failure_reason(), Some("Recording process exited unexpectedly"));
        assert_eq!(open_cut.wait_closed().err(), Some("Recording process exited unexpectedly"));

        let replay_permit = PublicationPermit::new().for_managed_save();
        let manual_permit = PublicationPermit::new().for_managed_save();
        let foreign_permit = PublicationPermit::new().for_managed_save();
        let mut status = AsyncSaveStatus { in_flight: 3, ..Default::default() };
        status.scoped_pending.insert(501, owner.clone());
        status.save_permits.insert(501, replay_permit.clone());
        status.replay_reads.insert(501, replay_ticket.clone());
        status.scoped_pending.insert(502, owner.clone());
        status.save_permits.insert(502, manual_permit.clone());
        status.scoped_pending.insert(503, foreign.clone());
        status.save_permits.insert(503, foreign_permit.clone());
        status.replay_reads.insert(503, replay_ticket);

        status.revoke_replays_for_scope(&owner);
        assert!(!replay_permit.valid());
        assert!(manual_permit.valid());
        assert!(foreign_permit.valid());

        // Existing saved recording at destination is never overwritten.
        let root = dir.path().join("recordings");
        let work = root.join(".replay-Ab12");
        ensure_safe_directory(&root).unwrap();
        ensure_safe_directory(&work).unwrap();
        let stage = work.join("tail.mp4");
        let existing = root.join("aurora_replay_42_100_0.mp4");
        fs::write(&stage, b"new-staged-clip").unwrap();
        fs::write(&existing, b"existing-saved-clip").unwrap();
        let identity = publication_root(&root).unwrap();
        let stamp = TrimSourceStamp::read(&stage).unwrap();
        assert_eq!(
            validate_publication_stage(&root, &identity, &stage, stamp, &existing),
            Err("Could not publish clip without overwriting media")
        );
        assert_eq!(fs::read(&existing).unwrap(), b"existing-saved-clip");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m28o_linux_background_failure_and_manual_close_recover_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let owner = scope(8);
        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            dir.path().join("recordings"),
            native_caps(),
        );
        mgr.config.mode = RecordingMode::Background;
        mgr.observe_running_scope(Some(owner.clone()));

        // 1. Background startup worker finishes without writing result (panic
        // / unreported unwind): poll_ring_start settles cleanly and recovers.
        let grant = mgr.authorize_scope(&owner).unwrap();
        mgr.readback_scope = Some((owner.clone(), RecordingMode::Background));
        mgr.background_armed = true;
        mgr.pending_ring = Some(PendingRing {
            scope: owner.clone(),
            deadline: Instant::now() + RING_START_TIMEOUT,
            cancelled: Arc::new(AtomicBool::new(false)),
            finished: Arc::new(AtomicBool::new(true)),
            result: Arc::new(Mutex::new(None)),
            worker: None,
        });
        assert_eq!(
            mgr.reconcile_current_capture_exit(Some(&owner)),
            Some("Replay capture ended unsuccessfully")
        );
        assert!(mgr.pending_ring.is_none());
        assert!(!mgr.background_armed);
        assert!(mgr.capture_scope.is_none());
        assert!(!grant.valid());
        assert_eq!(mgr.reconcile_current_capture_exit(Some(&owner)), None);

        // Explicit stop clears both ring_issue and background start_failure so
        // readback returns to Idle and a fresh attempt can be authorized.
        mgr.start_failure = Some((owner.clone(), RECORDING_VOLUME_FULL));
        mgr.stop_background_capture();
        assert!(mgr.ring_issue.is_none());
        assert!(mgr.start_failure.is_none());
        assert_eq!(
            mgr.scope_capability_readback(&owner).unwrap().phase,
            RecordingReadbackPhase::Idle
        );
        mgr.observe_running_scope(Some(owner.clone()));
        assert!(mgr.authorize_scope(&owner).is_ok());
        mgr.revoke_capture();

        // 2. Live RingCapture encountering disk/quota fault retires ring,
        // revokes in-flight replay permit, and recovers once stop completes.
        let rec_dir = dir.path().join("recordings");
        let ring_root = rec_dir.join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ring_root).unwrap();
        let ring_dir = Arc::new(tempfile::Builder::new().prefix("session-").tempdir_in(&ring_root).unwrap());
        let ledger = Arc::new(ReplayLedger::new(ring_dir.path().to_owned(), "ring_888_".into()));
        mgr.observe_running_scope(Some(owner.clone()));
        let live_grant = mgr.authorize_scope(&owner).unwrap();
        live_grant.bind_replay_source(&ledger).unwrap();
        mgr.readback_scope = Some((owner.clone(), RecordingMode::Background));
        mgr.background_armed = true;
        mgr.ring = Some(RingCapture {
            limits: Arc::clone(&live_grant.ring_limits),
            stop_flag: Arc::new(AtomicBool::new(false)),
            video: mgr.config.video(),
            expected_audio: false,
            started_unix_secs: 1,
            worker: None,
            directory: ring_dir,
            children: Arc::new(Mutex::new(vec![Capture::FrozenFixture])),
            ledger: Arc::clone(&ledger),
        });
        let replay_permit = PublicationPermit::new().for_managed_save();
        {
            let mut jobs = mgr.async_save.lock().unwrap();
            jobs.in_flight = 1;
            jobs.scoped_pending.insert(601, owner.clone());
            jobs.save_permits.insert(601, replay_permit.clone());
        }
        ledger.fail("Replay stopped: storage quota or segment integrity error");
        assert_eq!(
            mgr.reconcile_current_capture_exit(Some(&owner)),
            Some("Replay stopped: storage quota or segment integrity error")
        );
        assert!(!replay_permit.valid());
        assert!(mgr.ring.is_none());
        assert!(!mgr.background_armed);
        assert!(!live_grant.valid());
        let deadline = Instant::now() + Duration::from_secs(5);
        while mgr.ring_stopping.as_ref().is_some_and(|stopping| !stopping.is_retired()) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        record_scoped_save_receipt(
            &mgr.async_save,
            601,
            Some(owner.app_id),
            None,
            Some(owner.clone()),
            Err("Recording publication authorization revoked"),
            None,
            None,
        );
        mgr.sync_async_state();
        assert!(mgr.ring_stopping.is_none());
        mgr.observe_running_scope(Some(owner.clone()));
        assert!(mgr.authorize_scope(&owner).is_ok());
        mgr.revoke_capture();

        // 3. Manual source close immediately retires its bounded PCM tail fence.
        let manual_grant = CaptureGrant::new(owner.clone(), Instant::now());
        assert!(manual_grant.fence_manual_stop(&owner));
        assert!(manual_grant.manual_pcm.tail_current());
        let manual_permit = PublicationPermit::new()
            .for_manual_pcm_tail(Some(Arc::clone(&manual_grant.manual_pcm)))
            .for_managed_save();
        assert!(manual_grant.manual_pcm.tail_current());
        let outcome = finalize_manual_recording_with_permit(
            Some(Capture::FrozenFixture),
            None,
            None,
            None,
            None,
            &manual_permit,
            Some(&owner),
            602,
            None,
            None,
        );
        assert_eq!(outcome.err(), Some("Recording produced no video data"));
        assert!(!manual_grant.manual_pcm.tail_current());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w53_replay_encode_target_exhaustion_reports_typed_failure_and_releases_stage() {
        use ReplayEncodeFailure as Fail;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("recordings");
        ensure_safe_directory(&root).unwrap();
        let source = tempfile::tempdir_in(dir.path()).unwrap();
        let ledger = Arc::new(ReplayLedger::new(source.path().to_owned(), "ring_778_".into()));
        let begin = Instant::now();
        for i in 0..=20 {
            ledger.note_source_frame(begin + Duration::from_millis(i*100),1_000_000+i*100_000_000).unwrap();
        }
        let name = "ring_778_000000.ts";
        fs::write(source.path().join(name),b"synthetic fragment").unwrap();
        ledger.append_closed(&format!("{name},0.000,2.000")).unwrap();
        let owner = scope(9);
        let jobs = Mutex::new(AsyncSaveStatus::default());
        // The shell child writes a few synthetic bytes into the exact
        // wrapper-appended output and emits controlled FFmpeg-shaped logs.
        // It never starts FFmpeg/capture or exhausts a real disk.
        let full = "[out#0/mp4 @ 0x1234] Error writing trailer: No space left on device";
        let quota = "[out#0/mp4 @ 0x4321] Error closing file: Disk quota exceeded";
        let cases = [
            (full, "stderr", false, false, Fail::DestinationFull),
            (quota, "stderr", false, false, Fail::DestinationQuota),
            ("[out#0/mp4 @ 0x1234] Error muxing a packet\n[out#0/mp4 @ 0x1234] Task finished with error code: -28 (No space left on device)", "stderr", false, false, Fail::DestinationFull),
            ("[out#0/mp4 @ 0x1234] Task finished with error code: -28 (No space left on device)", "stderr", false, false, Fail::Unknown),
            ("[out#0/mp4 @ 0x1111] Error muxing a packet\n[out#0/mp4 @ 0x1234] Task finished with error code: -28 (No space left on device)", "stderr", false, false, Fail::Unknown),
            (full, "stdout", false, false, Fail::Unknown),
            ("[in#0/concat @ 0x1234] Error writing trailer: No space left on device", "stderr", false, false, Fail::Unknown),
            ("No space left on device", "stderr", false, false, Fail::Unknown),
            ("[out#1/mp4 @ 0x1234] Error writing trailer: No space left on device", "stderr", false, false, Fail::Unknown),
            (full, "no-target", false, false, Fail::Unknown),
            (full, "partial", false, false, Fail::Unknown),
            ("[out#0/mp4 @ 0x1234] Error writing trailer: No space left on device\n[out#0/mp4 @ 0x1234] Error closing file: Disk quota exceeded", "stderr", false, false, Fail::Unknown),
            (full, "temp-failure", false, false, Fail::Unknown),
            (full, "stderr", true, false, Fail::Timeout),
            (quota, "stderr", false, true, Fail::Revoked),
            (quota, "cancel", false, true, Fail::Revoked),
        ];
        for (step,(diagnostic,mode,timeout,revoke,expected)) in cases.into_iter().enumerate() {
            let job=step as u64+1;
            let target=root.join(format!("aurora_replay_42_100_{job}.mp4"));
            let permit=PublicationPermit::new().for_managed_save();
            permit.advance_save_job(SaveJobPhase::WritingClip);
            if mode=="cancel" {permit.4.as_ref().unwrap().attach_worker(std::thread::spawn(||{}));}
            {
                let mut state=jobs.lock().unwrap();
                state.in_flight+=1;
                state.scoped_pending.insert(job,owner.clone());
                state.save_permits.insert(job,permit.clone());
            }
            let work=tempfile::Builder::new().prefix(".replay-").tempdir_in(&root).unwrap();
            let stage=work.path().join("tail.mp4");
            let mut save=ReplaySegmentSave::claim(&ledger,0).unwrap();
            let result=complete_replay_staging(work,&mut save,|private| {
                let mut cmd=media_command(Path::new("/bin/sh"));
                cmd.args(["-c",r#"
                    if [ "$1" = no-target ]; then
                        printf '%s\n' "$2" >&2
                        exit 1
                    fi
                    printf 'fixture' > "$4" || exit 1
                    if [ "$1" = stdout ]; then
                        printf '%s\n' "$2"
                    elif [ "$1" = partial ]; then
                        printf '%s' "$2" >&2
                    else
                        printf '%s\n' "$2" >&2
                    fi
                    if [ "$3" = wait ]; then exec /bin/sleep 5; fi
                    exit 1
                "#,"replay-fixture",mode,diagnostic,if timeout||revoke {"wait"} else {"exit"}]);
                let current=|| {
                    if revoke && stage.exists() && permit.valid() {
                        if mode=="cancel" {assert!(permit.try_cancel_save_job());}
                        else {permit.revoke();}
                    }
                    permit.valid()
                };
                // Injection is expressly the unrelated stdout sink, not the destination.
                let stdout=|| if mode=="temp-failure" {
                    Err(io::ErrorKind::StorageFull.into())
                } else { tempfile::tempfile() };
                let outcome=bounded_replay_encode(&mut cmd,private,
                    if timeout {Duration::from_millis(250)} else {Duration::from_secs(3)},&current,stdout);
                assert_eq!(outcome,Err(expected));
                outcome.map_err(Fail::reason)?;
                panic!("a failed encoder must not reach publication");
            });
            drop(save);
            let reason=expected.reason();
            assert_eq!(result.unwrap_err(),reason);
            assert!(!stage.exists() && !target.exists());
            record_scoped_save_receipt(&jobs,job,Some(owner.app_id),Some(target.clone()),
                Some(owner.clone()),Err(reason),None,None);
            record_scoped_save_receipt(&jobs,job,Some(owner.app_id),Some(target.clone()),
                Some(owner.clone()),Err("duplicate callback"),None,None);
            let state=jobs.lock().unwrap();
            assert_eq!(state.completed[&job].result,Err(if mode=="cancel" {USER_CANCELLED} else {reason}));
            assert_eq!(state.completed[&job].recovery_path,None);
            assert!(state.last_completed_clip.is_none());
            assert_eq!(state.pending_delivery.len(),step+1);
            assert!(ledger.state.lock().unwrap().saved_replay_segments.is_empty());
            assert!(!permit.valid());
            assert_eq!(fs::read(source.path().join(name)).unwrap(),b"synthetic fragment");
        }
        assert_eq!(recovery::preview(&root,owner.account,|| true).unwrap(),
            recovery::RecordingRecoveryPreview::default());
        assert!(!fs::read_dir(&root).unwrap().any(|entry|
            entry.unwrap().file_name().to_str().is_some_and(|name|name.starts_with(".replay-"))));
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn w53_verified_replay_recovery_does_not_keep_unverified_work() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("recordings");
        ensure_safe_directory(&root).unwrap();
        let source_dir = tempfile::tempdir_in(dir.path()).unwrap();
        let ledger = Arc::new(ReplayLedger::new(source_dir.path().to_owned(), "ring_777_".into()));
        let begin = Instant::now();
        for i in 0..=20 {
            ledger.note_source_frame(begin + Duration::from_millis(i * 100),
                1_000_000 + i * 100_000_000).unwrap();
        }
        let segment = "ring_777_000000.ts";
        fs::write(source_dir.path().join(segment), b"synthetic closed fragment").unwrap();
        ledger.append_closed(&format!("{segment},0.000,2.000")).unwrap();
        let owner = scope(9);
        let jobs = Mutex::new(AsyncSaveStatus::default());
        let new_work = || new_replay_staging_dir(&root).unwrap();
        let claim = || ReplaySegmentSave::claim(&ledger, 0).unwrap();
        let assert_empty = || {
            assert!(!fs::read_dir(&root).unwrap().any(|entry| entry.unwrap().file_name()
                .to_str().is_some_and(|name| name.starts_with(".replay-"))));
        };

        // Nonzero and timeout produce the same empty encoder outcome; PTS
        // rejection comes from the real report validator with the original cut.
        let cases = [
            ("nonzero", "Failed to export actual replay interval"),
            ("timeout", "Failed to export actual replay interval"),
            ("pts", "Replay video does not cover the requested captured interval"),
            ("nonzero", "Failed to export actual replay interval"),
            ("storage", RECORDING_VOLUME_FULL),
            ("storage", RECORDING_FILESYSTEM_QUOTA),
            ("storage", RECORDING_VOLUME_READ_ONLY),
            ("storage", RECORDING_VOLUME_MISSING),
            ("storage", RECORDING_VOLUME_PERMISSION_DENIED),
            ("storage", RECORDING_VOLUME_IO_ERROR),
        ];
        for (step, (failure, reason)) in cases.into_iter().enumerate() {
            let job = step as u64 + 1;
            let target = root.join(format!("aurora_replay_42_100_{job}.mp4"));
            let permit = PublicationPermit::new().for_managed_save();
            permit.advance_save_job(SaveJobPhase::WritingClip);
            {
                let mut state = jobs.lock().unwrap();
                state.in_flight += 1;
                state.scoped_pending.insert(job, owner.clone());
                state.save_permits.insert(job, permit.clone());
            }
            let mut read = ledger.admit_at(2, begin + Duration::from_secs(2)).unwrap();
            let coverage = read.coverage.take().unwrap();
            let cut = read.begin..read.end;
            let closed = read.wait_closed_while(&|| true).unwrap();
            assert_eq!(closed.len(), 1);
            let result = complete_replay_staging(new_work(), &mut claim(), |work| {
                let staged = snapshot_ring_segment(&closed[0].path, source_dir.path(), work).unwrap();
                assert_ne!(staged, closed[0].path);
                drop(read); // the real pin drops after the copy, not after failure
                assert_eq!(ledger.state.lock().unwrap().readers, 0);
                fs::write(work.join("tail.mp4"), b"synthetic unfinished stage").unwrap();
                match failure {
                    "pts" => {
                        let make_report = |last_duration| {
                            let mut report = String::new();
                            for i in 0..20 {
                                let pts = replay_microseconds_text(i * 100_000);
                                let duration = if i == 19 { last_duration } else { "0.100000" };
                                let flags = if i == 0 { "K__" } else { "___" };
                                report.push_str(&format!(
                                    "packet|pts_time={pts}|duration_time={duration}|flags={flags}\n"));
                            }
                            report + "format|start_time=0.000000\n"
                        };
                        assert!(replay_verified_video_report(&make_report("0.100000"),
                            cut.clone(), 2_000, 20, &coverage, 1).is_some());
                        replay_verified_video_report(&make_report("0.010000"),
                            cut, 2_000, 20, &coverage, 1)
                            .ok_or("Replay video does not cover the requested captured interval")?;
                        panic!("short final PTS must not reach publication");
                    }
                    "nonzero" | "timeout" => Err("Failed to export actual replay interval"),
                    "storage" => Err(reason),
                    _ => unreachable!(),
                }
            });
            assert_eq!(result.unwrap_err(), reason);
            // The normal worker returns the exact failure with no path before
            // the UI can observe its receipt. Repeated failures are independent.
            assert_empty();
            record_scoped_save_receipt(&jobs, job, Some(owner.app_id), Some(target.clone()),
                Some(owner.clone()), Err(reason), None, None);
            record_scoped_save_receipt(&jobs, job, Some(owner.app_id), Some(target.clone()),
                Some(owner.clone()), Err("duplicate callback"), None, None);
            let state = jobs.lock().unwrap();
            let receipt = &state.completed[&job];
            assert_eq!(receipt.result, Err(reason));
            assert_eq!(receipt.recovery_path, None);
            assert!(state.last_completed_clip.is_none());
            assert_eq!(state.pending_delivery.len(), step + 1);
            assert!(!target.exists());
            assert!(ledger.state.lock().unwrap().saved_replay_segments.is_empty());
            assert!(!permit.valid());
            assert_eq!(fs::read(source_dir.path().join(segment)).unwrap(), b"synthetic closed fragment");
        }
        assert_eq!(recovery::preview(&root, owner.account, || true).unwrap(),
            recovery::RecordingRecoveryPreview::default());

        // Verify the actual durable note + hard link path independently.
        // A failed index leaves the exact visible file, never a saved receipt.
        let target = root.join("aurora_replay_42_100_60.mp4");
        let clip = complete_replay_staging(new_work(), &mut claim(), |work| {
            let stage = work.join("tail.mp4");
            fs::write(&stage, b"synthetic verified clip").unwrap();
            fs::File::open(&stage).unwrap().sync_all().unwrap();
            let stamp = TrimSourceStamp::read(&stage).unwrap();
            recovery::persist_note(&root, &stage, stamp, &target, &owner, 60, 2_000).unwrap();
            fs::hard_link(&stage, &target).unwrap();
            Ok(finish_linked_clip(&target, stamp, 2_000,
                || fs::File::open(&root)?.sync_all(),
                || fs::remove_file(&stage).is_ok(),
                |_| Err(io::ErrorKind::Other.into())))
        }).unwrap();
        assert_eq!(checked_saved_result(clip, Some(&owner), 60),
            (Err(UNCONFIRMED_INDEX), None, Some(target.clone())));
        assert_empty();
        assert_eq!(fs::read(&target).unwrap(), b"synthetic verified clip");
        assert!(ReplaySegmentSave::claim(&ledger, 0).is_err());

        // A real interruption after a verified, fsynced note (and with no
        // Rust destructor) remains cold-discoverable before link, too.
        let cold_work = new_work();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::symlink_metadata(cold_work.path()).unwrap().permissions().mode() & 0o077, 0);
        let stage = cold_work.path().join("tail.mp4");
        fs::write(&stage, b"synthetic cold stage").unwrap();
        fs::File::open(&stage).unwrap().sync_all().unwrap();
        let cold_stamp = TrimSourceStamp::read(&stage).unwrap();
        let cold_target = root.join("aurora_replay_42_100_61.mp4");
        recovery::persist_note(&root, &stage, cold_stamp, &cold_target, &owner, 61, 2_000).unwrap();
        let _interrupted = cold_work.keep(); // fixture only, simulates process interruption
        for job in [60, 61] {
            let notes = published_asset_dir(&root, false).unwrap();
            let note = notes.join(format!("recovery-{}-{job}.json", owner.account));
            let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&note).unwrap()).unwrap();
            value["writer"]["pid"] = serde_json::json!(std::process::id() % u32::MAX + 1);
            fs::write(note, serde_json::to_vec(&value).unwrap()).unwrap();
        }
        let preview = recovery::preview(&root, owner.account, || true).unwrap();
        assert_eq!((preview.review, preview.unavailable, preview.incomplete), (2, 0, false));
        assert!(stage.is_file());
        assert!(!cold_target.exists());

        // A private directory alone is not a verified stage. A changed
        // synthetic stage must stay unavailable, and preview must not repair it.
        let changed = b"synthetic stage no longer matching the journal";
        fs::write(&stage, changed).unwrap();
        let preview = recovery::preview(&root, owner.account, || true).unwrap();
        assert_eq!((preview.review, preview.unavailable, preview.incomplete), (1, 1, false));
        assert_eq!(fs::read(&stage).unwrap(), changed);
        assert_eq!(fs::read(&target).unwrap(), b"synthetic verified clip");
        assert!(!cold_target.exists());
    }

    #[test]
    fn m29x_volume_faults_classify_disk_errors_and_never_keep_replay_tempdir() {
        for (kind, expected) in [
            (io::ErrorKind::StorageFull, RECORDING_VOLUME_FULL),
            (io::ErrorKind::QuotaExceeded, RECORDING_FILESYSTEM_QUOTA),
            (io::ErrorKind::ReadOnlyFilesystem, RECORDING_VOLUME_READ_ONLY),
            (io::ErrorKind::NotFound, RECORDING_VOLUME_MISSING),
            (io::ErrorKind::PermissionDenied, RECORDING_VOLUME_PERMISSION_DENIED),
        ] {
            assert_eq!(recording_io_reason(io::Error::from(kind), "fallback"), expected);
            assert!(recording_storage_fault(expected));
        }

        // Real read-only root errors must still propagate unchanged after
        // retiring the old copied-fragments retention policy.
        let dir = tempfile::tempdir().unwrap();

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            for (errno, expected) in [
                (libc::EROFS, RECORDING_VOLUME_READ_ONLY),
                (libc::ENOENT, RECORDING_VOLUME_MISSING),
                (libc::ENODEV, RECORDING_VOLUME_MISSING),
                (libc::ENXIO, RECORDING_VOLUME_MISSING),
                (libc::ESTALE, RECORDING_VOLUME_MISSING),
                (libc::EACCES, RECORDING_VOLUME_PERMISSION_DENIED),
                (libc::EIO, RECORDING_VOLUME_IO_ERROR),
            ] {
                assert_eq!(recording_io_reason(io::Error::from_raw_os_error(errno), "fallback"), expected);
            }

            if unsafe { libc::geteuid() } != 0 {
                // Real export_live_tail against a read-only recordings root surfaces
                // permission denied and leaves zero .replay-* directories.
                let ring_root = dir.path().join("ring-src");
                fs::create_dir_all(&ring_root).unwrap();
                let ring_dir = Arc::new(
                    tempfile::Builder::new().prefix("session-").tempdir_in(&ring_root).unwrap(),
                );
                let ledger = Arc::new(ReplayLedger::new(
                    ring_dir.path().to_owned(),
                    "ring_777_".into(),
                ));
                let now = Instant::now();
                for i in 0..=20u64 {
                    ledger
                        .note_source_frame(now + Duration::from_millis(i * 100), 1_000_000 + i * 100_000_000)
                        .unwrap();
                }
                let seg_name = "ring_777_000000.ts";
                fs::write(ring_dir.path().join(seg_name), b"synthetic-ts").unwrap();
                ledger.append_closed(&format!("{seg_name},0.000,2.000")).unwrap();
                let read = ledger.admit_at(2, now + Duration::from_millis(2_000)).unwrap();

                let ro_root = dir.path().join("ro-recordings");
                ensure_safe_directory(&ro_root).unwrap();
                let target = ro_root.join("aurora_replay_42_100_0.mp4");
                let quota = PublicationQuota::new(
                    ro_root.clone(),
                    Arc::new(AtomicU64::new(1 << 20)),
                    1 << 20,
                    1 << 20,
                );
                let export_permit = PublicationPermit::new().for_managed_save();
                let owner = scope(9);
                fs::set_permissions(&ro_root, fs::Permissions::from_mode(0o500)).unwrap();
                let res = export_live_tail(
                    Path::new("synthetic-ffmpeg"),
                    Path::new("synthetic-ffprobe"),
                    VideoEncoder::X264,
                    None,
                    read,
                    ring_dir,
                    &ro_root,
                    &target,
                    &export_permit,
                    &owner,
                    77,
                    &quota,
                    false,
                );
                fs::set_permissions(&ro_root, fs::Permissions::from_mode(0o700)).unwrap();
                assert_eq!(res.err(), Some(RECORDING_VOLUME_PERMISSION_DENIED));
                assert!(!fs::read_dir(&ro_root).unwrap().flatten().any(|e| {
                    e.file_name().to_str().is_some_and(|n| n.starts_with(".replay-"))
                }));

                // PublicationQuota::publish propagates real PermissionDenied instead
                // of swallowing io::Error into "Recording quota unavailable".
                let stage_dir = ro_root.join(".replay-stage");
                ensure_safe_directory(&stage_dir).unwrap();
                let stage_file = stage_dir.join("tail.mp4");
                fs::write(&stage_file, b"synthetic-staged").unwrap();
                fs::set_permissions(&stage_file, fs::Permissions::from_mode(0o600)).unwrap();
                let stamp = TrimSourceStamp::read(&stage_file).unwrap();
                let pub_permit = PublicationPermit::new();
                fs::set_permissions(&ro_root, fs::Permissions::from_mode(0o100)).unwrap();
                let pub_res = quota.publish(
                    &ro_root,
                    &stage_file,
                    stamp,
                    &target,
                    &pub_permit,
                    || Ok(()),
                    || Ok(()),
                );
                fs::set_permissions(&ro_root, fs::Permissions::from_mode(0o700)).unwrap();
                assert_eq!(pub_res, Err(RECORDING_VOLUME_PERMISSION_DENIED));
            }
        }
    }
}
