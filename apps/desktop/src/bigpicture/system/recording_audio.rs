//! Game-only recording audio. The capture endpoint is isolated and has no
//! default source. Consent is independent of video and of the voice module.

use std::io;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

// A private error payload, not a general EINTR. Only the manual live fence
// can produce it. Owner, wake, route, clock and I/O errors are never retagged.
#[derive(Debug)]
struct ManualLiveReadFenced;

impl std::fmt::Display for ManualLiveReadFenced {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("manual stop fenced live game audio")
    }
}
impl std::error::Error for ManualLiveReadFenced {}

/// One original recording's raw read/explicit-stop fence. Tail state can
/// never authorize a read or renew a lease. Only already buffered bytes
/// may be drained, until the *original* deadline, with the existing route,
/// owner, source and wake checks. Holding the lock spans one nonblocking
/// read/write only, not a process probe or join.
#[derive(Debug,Default)]
pub(crate) struct ManualPcmFence {
    phase: std::sync::atomic::AtomicU8, // 0 live, 1 bounded tail, 2 retired
    deadline: Mutex<Option<Instant>>,
}
impl ManualPcmFence {
    pub(crate) fn live(&self)->bool {self.phase.load(Ordering::Acquire)==0}
    pub(crate) fn begin_tail(&self, now:Instant, deadline:Instant)->bool {
        let Ok(mut slot)=self.deadline.lock()else{return false;};
        if !self.live() || now>=deadline {return false;}
        *slot=Some(deadline);self.phase.store(1,Ordering::Release);true
    }
    pub(crate) fn tail_current(&self)->bool {
        self.phase.load(Ordering::Acquire)==1 && self.deadline.lock().is_ok_and(|slot|
            slot.is_some_and(|until|Instant::now()<until)) && self.phase.load(Ordering::Acquire)==1
    }
    pub(crate) fn retire(&self) {
        let _slot=self.deadline.lock().unwrap_or_else(|e|e.into_inner());
        self.phase.store(2,Ordering::Release);
    }
    fn closed_read_error(&self) -> io::Error {
        if self.phase.load(Ordering::Acquire) == 1 {
            io::Error::new(io::ErrorKind::Interrupted, ManualLiveReadFenced)
        } else {
            io::ErrorKind::Interrupted.into()
        }
    }
    fn read_live<T>(&self, action:impl FnOnce()->io::Result<T>)->io::Result<T>{
        let _slot=self.deadline.lock().map_err(|_|io::ErrorKind::Interrupted)?;
        if !self.live(){return Err(self.closed_read_error());}
        action()
    }
    pub(super) fn write_tail<T>(&self, action:impl FnOnce()->io::Result<T>)->io::Result<T>{
        let slot=self.deadline.lock().map_err(|_|io::ErrorKind::Interrupted)?;
        if self.phase.load(Ordering::Acquire)!=1 || !slot.is_some_and(|until|Instant::now()<until){
            return Err(io::ErrorKind::Interrupted.into());
        }
        action()
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
use std::sync::atomic::AtomicU64;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use playback_process::PlaybackProcess;

// The private pw-cat receiver fixes its raw input layout/rate. The recording
// feed is always stereo S16LE; proven mono is normalized without resampling.
// A game/graph quantum must not redefine this sample clock.
const SAMPLE_RATE: u64 = 48_000;
const FRAME_BYTES: usize = 4; // stereo S16LE
const CHUNK_BYTES: usize = 960 * FRAME_BYTES; // 20 ms, independent of pipe reads
// Raw stdout has no hardware timestamps. Initial drain-to-read must be
// close; the steady stream can tolerate bounded jitter inside the recording
// feed's 150 ms freshness gate. Neither waits nor reads can re-anchor.
const MAX_FIRST_CLOCK_DRIFT_NS: u64 = 40_000_000;
const MAX_CLOCK_DRIFT_NS: u64 = 130_000_000;
// Recovery is a bounded, separately proved episode, not fresh permission.
pub(super) const AUDIO_REJOIN_LIMIT_NS:u64=3_000_000_000;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InputLayout {
    #[default]
    Stereo,
    Mono,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
impl InputLayout {
    fn channels(self) -> usize {
        match self { Self::Mono => 1, Self::Stereo => 2 }
    }

    fn frame_bytes(self) -> usize { self.channels() * 2 }

    fn chunk_bytes(self) -> usize { 960 * self.frame_bytes() }

    fn complete_raw_bytes(self, raw: usize) -> usize {
        (raw / self.frame_bytes()) * self.frame_bytes()
    }

    // SampleClock sees the normalized stereo output, never the byte-rate of
    // the input pipe. An odd mono byte is not a completed sample.
    fn buffered_stereo_bytes(self, raw: usize) -> usize {
        match self {
            Self::Stereo => raw,
            Self::Mono => (raw / self.frame_bytes()) * FRAME_BYTES,
        }
    }

    fn channel_args(self) -> [&'static str; 2] {
        match self {
            Self::Stereo => ["--channels=2", "--channel-map=FL,FR"],
            Self::Mono => ["--channels=1", "--channel-map=mono"],
        }
    }
}

fn pcm_frames_ns(frames: usize) -> Option<u64> {
    u64::try_from(frames).ok()?.checked_mul(1_000_000_000).map(|n| n / SAMPLE_RATE)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
mod evidence {
    use super::{Admission, AtomicU64, MonitorActive, Ordering, denied, io};

    const MAX_AGE_NS: u64 = 650_000_000;
    const RETIRED: u64 = u64::MAX;

    pub(super) fn fresh(sampled: u64, now: u64) -> bool {
        sampled != 0
            && sampled != RETIRED
            && now
                .checked_sub(sampled)
                .is_some_and(|age| age <= MAX_AGE_NS)
    }

    pub(super) struct Sample(u64);

    pub(super) fn sample_route(
        clock: impl Fn() -> io::Result<u64>,
        verify_pulse: impl FnOnce() -> io::Result<()>,
        verify_graph: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Sample> {
        // Timestamp before either probe. A fast final graph result cannot
        // make an older Pulse observation fresh again.
        let sampled = clock()?;
        verify_pulse()?;
        if !fresh(sampled, clock()?) {
            return Err(denied("game audio graph observation expired"));
        }
        verify_graph()?;
        if !fresh(sampled, clock()?) {
            return Err(denied("game audio graph observation expired"));
        }
        Ok(Sample(sampled))
    }

    #[derive(Default)]
    pub(super) struct Published(AtomicU64);

    impl Published {
        pub(super) fn load(&self) -> u64 {
            self.0.load(Ordering::Acquire)
        }

        pub(super) fn is_retired(&self) -> bool {
            self.load() == RETIRED
        }

        pub(super) fn retire(&self) {
            self.0.store(RETIRED, Ordering::Release);
        }

        // Only the independently fenced pause path may unset a live proof.
        // Never reset the terminal sentinel or forgive a previously expired
        // observation; ordinary refresh retains its original strict rule.
        pub(super) fn suspend(&self, now:u64) -> bool {
            let old=self.load();
            if old==0 {return true;}
            fresh(old,now) && self.0.compare_exchange(old,0,Ordering::AcqRel,Ordering::Acquire).is_ok()
        }

        fn publish(&self, sample: Sample, now: u64) -> bool {
            let previous = self.load();
            // An expired previous proof cannot be bridged with buffered PCM.
            // Reject stale replies and leave a concurrent retirement terminal.
            if !fresh(sample.0, now)
                || (previous != 0 && (sample.0 <= previous || !fresh(previous, now)))
            {
                return false;
            }
            self.0
                .compare_exchange(
                    previous,
                    sample.0,
                    Ordering::Release,
                    Ordering::Relaxed,
                )
                .is_ok()
        }
    }

    pub(super) fn publish(
        grant: &Admission,
        sample: Sample,
        clock: impl FnOnce() -> io::Result<u64>,
    ) -> io::Result<()> {
        grant.require_live_probe()?;
        let now = clock()?;
        grant.require_live_probe()?;
        publish_sample(grant, sample, now)
    }

    // Only the atomic publication and manual live gate may run under a
    // source fence. Clock and consent callbacks must stay outside that lock.
    fn publish_sample(grant: &Admission, sample: Sample, now: u64) -> io::Result<()> {
        let publish = || {
            if grant.route_evidence.publish(sample, now) {
                Ok(())
            } else {
                Err(denied("game audio graph observation expired or retired"))
            }
        };
        // Linearize publication against begin_tail: no new proof stamps
        // after Stop. The gate spans only the atomic publish, not a probe.
        match &grant.manual_pcm {
            Some(gate) => gate.read_live(publish),
            None => publish(),
        }
    }

    pub(super) fn monitor_active(
        grant: &Admission,
        sample: Sample,
        clock: impl Fn() -> io::Result<u64>,
        drain: impl FnOnce() -> io::Result<()>,
        verify_after_drain: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let action = grant.source_fence.monitor_active_plan(sample.0, clock()?)?;
        let anchor = match action {
            MonitorActive::Ignore => return Ok(()),
            MonitorActive::Refresh(_) => None,
            MonitorActive::Resume(_) => {
                drain()?;
                let anchor = clock()?;
                verify_after_drain()?;
                Some(anchor)
            }
        };
        grant.require_live_probe()?;
        let now = clock()?;
        grant.require_live_probe()?;
        grant.source_fence.commit_monitor_active(action, anchor, || publish_sample(grant, sample, now))
    }

    pub(super) fn refresh(
        grant: &Admission,
        check: impl FnOnce() -> io::Result<Sample>,
        clock: impl FnOnce() -> io::Result<u64>,
    ) -> bool {
        match check().and_then(|sample| publish(grant, sample, clock)) {
            Ok(()) => true,
            Err(error) => {
                grant.handle_monitor_error(&error);
                false
            }
        }
    }
}


#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
mod delivery {
    use super::{Admission, SampleClock, TimestampedPcm, evidence, io};

    pub(super) fn verify(
        grant: &Admission,
        verify_owner: impl FnOnce() -> io::Result<()>,
        clock: impl FnOnce() -> io::Result<u64>,
    ) -> io::Result<u64> {
        verify_with(grant, || grant.current(grant.epoch), verify_owner, clock)
    }

    // This path is only for a packet that the live manual read gate
    // already removed from the private receiver. Stop can win before the
    // post-read proof, but it cannot grant a fresh read or relax that proof.
    pub(super) fn verify_buffered(
        grant: &Admission,
        verify_owner: impl FnOnce() -> io::Result<()>,
        clock: impl FnOnce() -> io::Result<u64>,
    ) -> io::Result<u64> {
        verify_with(grant, || grant.current(grant.epoch) || grant.stop_tail_current(),
            verify_owner, clock)
    }

    fn verify_with(
        grant:&Admission, current:impl Fn()->bool,
        verify_owner:impl FnOnce()->io::Result<()>, clock:impl FnOnce()->io::Result<u64>,
    )->io::Result<u64>{
        let current_error = || {
            if grant.monitor_tail_current() {
                // Only a proven explicit live fence may short-circuit the
                // caller without purging that original receiver's tail.
                grant.manual_pcm.as_ref().unwrap().closed_read_error()
            } else {
                grant.error()
            }
        };
        if !current() || grant.source_fence.observed_reason().is_some() {
            return Err(current_error());
        }
        verify_owner()?;
        let Some((generation,_))=grant.source_fence.active_stamp()? else {
            return Err(io::ErrorKind::WouldBlock.into());
        };
        let sampled = grant.route_evidence.load();
        let Some((again,_))=grant.source_fence.active_stamp()? else {
            return Err(io::ErrorKind::WouldBlock.into());
        };
        if again!=generation {return Err(io::ErrorKind::Interrupted.into());}
        let now = clock()?;
        if !evidence::fresh(sampled, now) {
            // Do not retire a later episode on behalf of a stale observation.
            grant.source_fence.retire_active_generation(generation)?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "game audio graph observation expired",
            ));
        }
        // Invalidation may race a read or the clock. Do not let that
        // packet out even if the preceding process/graph check succeeded.
        if !current() || grant.route_evidence.is_retired() {
            return Err(current_error());
        }
        // A detected break can latch Lost before the monitor finishes
        // retiring published evidence; Lost(None) is just as terminal.
        grant.source_fence.submit_generation(generation,false, || Ok(now))
    }

    pub(super) fn read_if_admitted<T>(
        grant: &Admission,
        read: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        if !grant.current(grant.epoch) {
            return Err(grant.error());
        }
        grant.source_fence.observe(|| {
            if grant.route_evidence.is_retired() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            read()
        })
    }

    pub(super) fn validate_pcm<T>(
        pcm: &mut [u8],
        check: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        check().inspect_err(|_| pcm.fill(0))
    }

    pub(super) fn stop_reason(error: &io::Error) -> &'static str {
        match error.kind() {
            io::ErrorKind::TimedOut => "game audio graph observation expired",
            io::ErrorKind::BrokenPipe => "isolated game audio receiver disappeared",
            _ => "managed game audio owner or recording scope disappeared or changed",
        }
    }

    pub(super) fn finish_stop_tail(
        grant: &Admission,
        clock_generation: u64,
        sample_clock: &mut SampleClock,
        verify_owner: impl FnOnce() -> io::Result<()>,
        clock: impl FnOnce() -> io::Result<u64>,
        mut take_or_clear: impl FnMut(bool) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<Option<TimestampedPcm>> {
        // An ordinary stop may commit only already-buffered complete frames
        // from an unbroken, unrevoked, freshly evidenced active generation.
        // Route loss, mute, pause, or revocation scrubs buffered bytes instead.
        let current=||grant.current(grant.epoch)||grant.stop_tail_current();
        let now = match verify_with(grant, current, verify_owner, clock) {
            Ok(now) => now,
            Err(error) => {
                sample_clock.retire();
                let _ = take_or_clear(false);
                if current() {
                    grant.source_fence.retire(true);
                } else {
                    grant.source_fence.retire(false);
                }
                grant.route_evidence.retire();
                return Err(error);
            }
        };
        let result = grant.source_fence.finish_ordinary_stop(clock_generation, || {
            if !current() || grant.route_evidence.is_retired() {
                sample_clock.retire();
                let _ = take_or_clear(false);
                grant.route_evidence.retire();
                // finish_ordinary_stop already holds the Current source lock.
                // Looking up an observed source reason here would relock it.
                return Err(grant.authority_error());
            }
            if !evidence::fresh(grant.route_evidence.load(), now) {
                sample_clock.retire();
                let _ = take_or_clear(false);
                grant.route_evidence.retire();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "game audio graph observation expired",
                ));
            }
            grant.route_evidence.retire();
            match take_or_clear(true)? {
                Some(pcm) => {
                    let mut packet = sample_clock.finish_tail(grant.epoch, now, pcm)?;
                    packet.source_generation = clock_generation;
                    Ok(Some(packet))
                }
                None => {
                    sample_clock.retire_at(grant.epoch, now)?;
                    Ok(None)
                }
            }
        });
        if result.is_err() {
            sample_clock.retire();
            let _ = take_or_clear(false);
        }
        result
    }
}

// A receipt is tied to a single wake generation and boot/monotonic offset.
// MONOTONIC deliberately excludes suspend, so graph/PCM age on that clock
// alone cannot tell a buffered pre-suspend packet from a current one.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy)]
pub(super) struct WakeFence {
    epoch: u64,
    suspended_min_ns: u64,
    suspended_max_ns: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WakeFence {
    const MAX_SAMPLE_WINDOW_NS: u64 = 2_000_000;
    const CLOCK_SLOP_NS: u64 = 10_000;

    fn observe(epoch: u64, before: u64, boot: u64, after: u64) -> Option<Self> {
        if before == 0 || after.checked_sub(before)? > Self::MAX_SAMPLE_WINDOW_NS {
            return None;
        }
        Some(Self {
            epoch,
            suspended_min_ns: boot.saturating_sub(after),
            suspended_max_ns: boot.checked_sub(before)?,
        })
    }

    fn accepts(self, observed: Self) -> bool {
        self.epoch == observed.epoch
            && self.suspended_min_ns
                <= observed.suspended_max_ns.saturating_add(Self::CLOCK_SLOP_NS)
            && observed.suspended_min_ns
                <= self.suspended_max_ns.saturating_add(Self::CLOCK_SLOP_NS)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn current() -> io::Result<Self> {
        wake_observation().map(|(fence, _)| fence)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn ensure_current(self) -> io::Result<()> {
        self.verify(Self::current().map_err(|_| denied("recording wake clock could not be verified"))?)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn epoch_current(self) -> bool {
        self.epoch == crate::odin_resume::recovery::global_wake_epoch()
    }

    fn verify(self, observed: Self) -> io::Result<()> {
        if self.accepts(observed) {
            Ok(())
        } else {
            Err(denied("recording source crossed suspend or wake generation"))
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn clock_ns(clock: libc::clockid_t) -> io::Result<u64> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the supplied POSIX clock ID writes one initialized timespec.
    if unsafe { libc::clock_gettime(clock, &mut ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let nanos = u32::try_from(ts.tv_nsec).ok().filter(|n| *n < 1_000_000_000);
    u64::try_from(ts.tv_sec)
        .ok()
        .and_then(|secs| secs.checked_mul(1_000_000_000))
        .and_then(|base| base.checked_add(u64::from(nanos?)))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid recording clock"))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn mono_ns() -> io::Result<u64> {
    clock_ns(libc::CLOCK_MONOTONIC)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn wake_observation() -> io::Result<(WakeFence, u64)> {
    use crate::odin_resume::recovery::global_wake_epoch;

    let epoch = global_wake_epoch();
    // BOOTTIME detects suspend even before the dedicated wake event arrives.
    // Retry a wide scheduler interval only; never accept a changed epoch.
    for _ in 0..3 {
        let before = mono_ns()?;
        let boot = clock_ns(libc::CLOCK_BOOTTIME)?;
        let after = mono_ns()?;
        if global_wake_epoch() != epoch {
            return Err(denied("recording wake generation changed"));
        }
        if let Some(fence) = WakeFence::observe(epoch, before, boot, after) {
            return Ok((fence, after));
        }
    }
    Err(denied("recording wake clock could not be verified"))
}

/// Implemented by the recording manager's real, currently observed game scope.
/// A browsing AppId or display label is not a recording scope.
pub(crate) trait RecordingAudioScope {
    fn recording_audio_key(&self) -> (u64, u32, u64, &str);
}

#[derive(Clone, Eq, PartialEq)]
struct Key {
    account: u64,
    app_id: u32,
    session: u64,
    output: String,
}

impl Key {
    fn from_scope<S: RecordingAudioScope + ?Sized>(scope: &S) -> io::Result<Self> {
        let (account, app_id, session, output) = scope.recording_audio_key();
        if account == 0
            || app_id == 0
            || session == 0
            || output.is_empty()
            || output.len() > 128
            || !output
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        {
            return Err(denied("missing current game recording scope"));
        }
        Ok(Self {
            account,
            app_id,
            session,
            output: output.to_owned(),
        })
    }
}

// The native ticket is opaque and non-Clone; other platforms cannot mint one.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use crate::odin_sway::game_capture::RecordingAudioIntent;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) enum RecordingAudioIntent {}

/// Populated only by the managed launch/lifecycle owner, never by stream name.
/// Linux verifies all three fields again against the running process.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct GamePlaybackOwner {
    pid: u32,
    start_ticks: u64,
    cgroup: String,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    process: Option<PlaybackProcess>,
}

impl GamePlaybackOwner {
    pub(crate) fn new(pid: u32, start_ticks: u64, cgroup: String) -> io::Result<Self> {
        if pid <= 1
            || start_ticks == 0
            || !cgroup.starts_with('/')
            || cgroup.len() > 4096
            || cgroup[1..].split('/').any(|part| matches!(part, "" | "." | ".."))
            || cgroup.chars().any(char::is_control)
        {
            return Err(denied("missing managed game process identity"));
        }
        Ok(Self {
            pid,
            start_ticks,
            cgroup,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            process: None,
        })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn from_observed(
        process: PlaybackProcess,
        start_ticks: u64,
        cgroup: String,
    ) -> io::Result<Self> {
        let mut owner = Self::new(process.pid, start_ticks, cgroup)?;
        owner.process = Some(process);
        owner.verify_live()?;
        Ok(owner)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn verify_live(&self) -> io::Result<()> {
        let process = self
            .process
            .as_ref()
            .ok_or_else(|| denied("managed game process was not pinned"))?;
        let birth = || process.stat().ok().and_then(|s| live_process_birth(&s, self.pid));
        self.verify_observed(birth, || process.cgroup())
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn verify_observed(
        &self,
        birth: impl Fn() -> Option<u64>,
        cgroup: impl FnOnce() -> io::Result<String>,
    ) -> io::Result<()> {
        if birth() != Some(self.start_ticks) {
            return Err(denied("managed game process disappeared or changed"));
        }
        let cgroup = cgroup().map_err(|_| denied("managed game cgroup unavailable"))?;
        let mut paths = cgroup.lines().filter_map(|line| line.strip_prefix("0::"));
        if paths.next() != Some(self.cgroup.as_str())
            || paths.next().is_some()
            || birth() != Some(self.start_ticks)
        {
            return Err(denied("managed game process generation changed"));
        }
        Ok(())
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod playback_process {
    use super::{Arc, denied, invalid, io};
    use std::{
        fs::File,
        io::Read,
        os::{fd::AsRawFd, unix::fs::MetadataExt},
    };

    /// Hold the original proc directory. Relative reads through this handle
    /// are for that task or fail, rather than reopening a recycled PID. Keep
    /// dev/inode in the scope comparison while the original handle pins it.
    #[derive(Clone)]
    pub(crate) struct PlaybackProcess {
        dir: Arc<File>,
        pub(super) pid: u32,
        device: u64,
        inode: u64,
    }

    impl PartialEq for PlaybackProcess {
        fn eq(&self, other: &Self) -> bool {
            (self.pid, self.device, self.inode) == (other.pid, other.device, other.inode)
        }
    }

    impl Eq for PlaybackProcess {}

    impl PlaybackProcess {
        pub(crate) fn observe(pid: u32) -> io::Result<Self> {
            if pid < 2 {
                return Err(denied("managed game process unavailable"));
            }
            let dir = File::open(format!("/proc/{pid}"))?;
            let metadata = dir.metadata()?;
            // SAFETY: geteuid takes no arguments.
            if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
                return Err(denied("managed game process has a different owner"));
            }
            Ok(Self {
                dir: Arc::new(dir),
                pid,
                device: metadata.dev(),
                inode: metadata.ino(),
            })
        }

        fn read(&self, name: &'static str) -> io::Result<String> {
            const LIMIT: u64 = 16 * 1024;
            // self.dir keeps this descriptor valid for the whole read.
            let file = File::open(format!("/proc/self/fd/{}/{name}", self.dir.as_raw_fd()))?;
            let mut value = String::new();
            file.take(LIMIT + 1).read_to_string(&mut value)?;
            if value.len() as u64 > LIMIT {
                return Err(invalid("managed game process metadata exceeds limit"));
            }
            Ok(value)
        }

        pub(crate) fn stat(&self) -> io::Result<String> {
            // The task can change credentials without changing its start time.
            // SAFETY: geteuid takes no arguments.
            if self.dir.metadata()?.uid() != unsafe { libc::geteuid() } {
                return Err(denied("managed game process has a different owner"));
            }
            self.read("stat")
        }

        pub(crate) fn cgroup(&self) -> io::Result<String> {
            self.read("cgroup")
        }
    }
}

/// Clones share a one-shot open and a revocation fence. Construct only from the
/// explicit game-audio choice of the confirmation bound to the current game.
/// 'still_current' must be a cheap, fail-closed lifecycle observation: owner,
/// game, playing generation, exclusive output and consent all still match.
#[derive(Clone)]
pub(crate) struct RecordingAudioReceipt(Arc<Admission>);

// A hard failure observed on the authorized source cannot turn into a normal
// Stop merely because the owner revokes consent before the PCM worker notices.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PcmSourceState {
    #[default]
    Current,
    // An idle pipe can request a probe, but only a complete graph snapshot
    // with the same pinned playback/receiver/links explicitly paused can
    // prove the break. Active/unknown alone cannot re-anchor an idle pipe.
    Paused { since:u64, proved:bool },
    Stopped,
    Lost(Option<&'static str>),
}

#[derive(Clone,Copy,Default)]
struct PcmSourceSnapshot {
    state:PcmSourceState,
    generation:u64,
    anchor:u64,
}

// Read-only timing evidence for one previously proved same-source rejoin.
// It is not a receipt, a permission to read, or a new watchdog epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProvedRejoinBlock {
    pub(super) generation:u64,
    pub(super) anchor_ns:u64,
    pub(super) end_ns:u64,
    pub(super) deadline_ns:u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ProvedRejoinBlock {
    pub(super) fn matches_first(self,generation:u64,pts:u64,end:u64)->bool {
        self.generation==generation && self.anchor_ns==pts && self.end_ns==end
    }
}

// Busy carries only a historical timing limit, never live evidence or PCM access.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RejoinSample {
    Busy(ProvedRejoinBlock),
    Proved(ProvedRejoinBlock),
    Unproved,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
#[derive(Clone, Copy)]
enum MonitorActive {
    Refresh(u64),
    Resume(u64),
    Ignore,
}

#[derive(Default)]
struct PcmSourceFence {
    state: Mutex<PcmSourceSnapshot>,
    // Published only by a proved resume. Historical timing never admits a packet.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    last_resume: Mutex<Option<(u64, u64)>>,
}

impl PcmSourceFence {
    fn retire(&self, lost: bool) {
        if let Ok(mut state) = self.state.lock()
            && matches!(state.state,PcmSourceState::Current|PcmSourceState::Paused{..})
        {
            // A segment retired with an unresolved pause cannot certify a
            // complete audio tail as an ordinary stop.
            state.state = if lost || matches!(state.state,PcmSourceState::Paused{..}) {
                PcmSourceState::Lost(None)
            } else { PcmSourceState::Stopped };
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn retire_observed_source_loss(&self, reason: &'static str) {
        // Only completed, affirmative source evidence can reach here.
        // A canceled probe or disappearance of our private receiver on
        // shutdown is not this evidence. A known break overrides Stop.
        if let Ok(mut state) = self.state.lock()
            && !matches!(state.state, PcmSourceState::Lost(Some(_)))
        {
            state.state = PcmSourceState::Lost(Some(reason));
        }
    }

    // This witness is admission-local and read-only. A busy/pending source
    // stays unknown; an observed terminal break must never look rejoinable.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn readback_generation(
        &self,
        allow_stopped: bool,
        current_is_proven: impl FnOnce() -> bool,
    ) -> Result<Option<u64>, &'static str> {
        let Ok(state) = self.state.try_lock() else { return Ok(None); };
        match state.state {
            PcmSourceState::Current if current_is_proven() => Ok(Some(state.generation)),
            PcmSourceState::Stopped if allow_stopped => Ok(Some(state.generation)),
            PcmSourceState::Lost(reason) => Err(reason.unwrap_or("Game audio recording failed")),
            _ => Ok(None),
        }
    }

    // Display-only: distinguish the already-proved bounded same-source
    // pause from an unknown route, without turning it into PCM permission.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn rebuilding(&self, now:u64, current_is_proven: impl FnOnce()->bool) -> bool {
        let Ok(state)=self.state.try_lock() else { return false; };
        state.generation!=0 && match state.state {
            PcmSourceState::Paused{since,proved:true} =>
                now.checked_sub(since).is_some_and(|age|age<=AUDIO_REJOIN_LIMIT_NS),
            PcmSourceState::Current => current_is_proven(),
            _ => false,
        }
    }

    // Only resume() can publish a nonzero anchor on the next generation,
    // and only after a proved bounded pause. No probe/refresh, lock wait or
    // subsequent observation can move that anchor. Use the existing first
    // SampleClock block/drift bound, not an added grace or rolling timeout.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn sample_rejoin(&self, previous_generation: u64, now: u64,
        current_is_proven: impl FnOnce() -> bool) -> RejoinSample {
        use std::sync::TryLockError;
        // No callbacks while holding either lock. If the source is busy,
        // resume's immutable stamp only bounds a subsequent metadata sample.
        let snapshot = || {
            let (generation, anchor, busy) = match self.state.try_lock() {
                Ok(state) if state.state == PcmSourceState::Current =>
                    (state.generation, state.anchor, false),
                Err(TryLockError::WouldBlock) => {
                    let Ok(last) = self.last_resume.try_lock() else { return RejoinSample::Unproved; };
                    let Some((g, a)) = *last else { return RejoinSample::Unproved; };
                    (g, a, true)
                }
                _ => return RejoinSample::Unproved, // Includes a poisoned source fence.
            };
            if previous_generation.checked_add(1) != Some(generation) || anchor == 0 || now < anchor {
                return RejoinSample::Unproved;
            }
            let Some(end_ns) = pcm_frames_ns(CHUNK_BYTES / FRAME_BYTES)
                .and_then(|span| anchor.checked_add(span)) else { return RejoinSample::Unproved; };
            let Some(deadline_ns) = end_ns.checked_add(MAX_FIRST_CLOCK_DRIFT_NS) else {
                return RejoinSample::Unproved;
            };
            if now >= deadline_ns { return RejoinSample::Unproved; }
            let window = ProvedRejoinBlock { generation, anchor_ns: anchor, end_ns, deadline_ns };
            if busy { RejoinSample::Busy(window) } else { RejoinSample::Proved(window) }
        };
        let first = snapshot();
        if first == RejoinSample::Unproved || !current_is_proven() { return RejoinSample::Unproved; }
        match first {
            RejoinSample::Proved(before) => match snapshot() {
                again @ (RejoinSample::Proved(after) | RejoinSample::Busy(after))
                    if before == after => again,
                _ => RejoinSample::Unproved,
            },
            other => other,
        }
    }

    #[cfg(test)]
    fn proved_rejoin_block(&self, previous_generation: u64, now: u64,
        current_is_proven: impl FnOnce() -> bool) -> Option<ProvedRejoinBlock> {
        match self.sample_rejoin(previous_generation, now, current_is_proven) {
            RejoinSample::Proved(proof) => Some(proof),
            _ => None,
        }
    }

    fn observed_reason(&self) -> Option<&'static str> {
        self.state.lock().ok().and_then(|state| match state.state {
            PcmSourceState::Lost(reason) => reason,
            _ => None,
        })
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn lost(&self) -> bool {
        self.state.lock().map_or(true, |state| matches!(state.state, PcmSourceState::Lost(_)))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn active_stamp(&self)->io::Result<Option<(u64,u64)>> {
        let state=self.state.lock().map_err(|_|invalid("game PCM source fence unavailable"))?;
        match state.state {
            PcmSourceState::Current=>Ok(Some((state.generation,state.anchor))),
            PcmSourceState::Paused{..}=>Ok(None),
            PcmSourceState::Stopped=>Err(io::ErrorKind::Interrupted.into()),
            PcmSourceState::Lost(reason)=>Err(invalid(reason.unwrap_or("game PCM source generation was lost"))),
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn pause(&self,now:u64,proved:bool,expected:Option<u64>,clear_proof:impl FnOnce()->bool)->io::Result<bool> {
        let mut state=self.state.lock().map_err(|_|invalid("game PCM source fence unavailable"))?;
        if now==0 {return Err(invalid("missing game audio pause clock"));}
        if expected.is_some_and(|generation|generation!=state.generation){return Ok(false);}
        match state.state {
            PcmSourceState::Current=>{
                state.generation=state.generation.checked_add(1).ok_or_else(||invalid("game audio episode exhausted"))?;
                state.state=PcmSourceState::Paused{since:now,proved};
            }
            PcmSourceState::Paused{since,proved:old} if now.checked_sub(since).is_some_and(|age|age<=AUDIO_REJOIN_LIMIT_NS)=>{
                state.state=PcmSourceState::Paused{since,proved:old||proved};
            }
            _=>return Err(invalid("game audio pause cannot be rejoined")),
        }
        // Source generation and evidence are fenced together. A monitor or
        // Stop cannot interleave a reset with a newly published episode.
        if !clear_proof() {
            state.state=PcmSourceState::Lost(None);
            return Err(invalid("game audio graph evidence expired before pause"));
        }
        Ok(true)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn monitor_active_plan(&self, sampled: u64, now: u64) -> io::Result<MonitorActive> {
        let state = self.state.lock().map_err(|_| invalid("game PCM source fence unavailable"))?;
        match state.state {
            PcmSourceState::Current if sampled <= state.anchor => Ok(MonitorActive::Ignore),
            PcmSourceState::Current => Ok(MonitorActive::Refresh(state.generation)),
            PcmSourceState::Paused { since, proved }
                if now.checked_sub(since).is_some_and(|age| age <= AUDIO_REJOIN_LIMIT_NS) => {
                // A reply delivered after a pause is not proof that its Pulse
                // and graph observations started after the pause.
                if sampled <= since {
                    Ok(MonitorActive::Ignore)
                } else if proved {
                    Ok(MonitorActive::Resume(state.generation))
                } else {
                    Err(invalid("game audio pause could not be verified"))
                }
            }
            PcmSourceState::Paused { .. } => Err(invalid("game audio rejoin expired")),
            PcmSourceState::Stopped => Err(io::ErrorKind::Interrupted.into()),
            PcmSourceState::Lost(reason) =>
                Err(invalid(reason.unwrap_or("game PCM source generation was lost"))),
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn commit_monitor_active(
        &self, action: MonitorActive, anchor: Option<u64>,
        publish: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let mut state = self.state.lock().map_err(|_| invalid("game PCM source fence unavailable"))?;
        match (action, state.state) {
            (_, PcmSourceState::Lost(reason)) =>
                Err(invalid(reason.unwrap_or("game PCM source generation was lost"))),
            (_, PcmSourceState::Stopped) => Err(io::ErrorKind::Interrupted.into()),
            (MonitorActive::Refresh(generation), PcmSourceState::Current)
                if generation == state.generation => publish(),
            (MonitorActive::Resume(generation), PcmSourceState::Paused { since, proved: true })
                if generation == state.generation => {
                let anchor = anchor.filter(|anchor| anchor.checked_sub(since)
                    .is_some_and(|age| age <= AUDIO_REJOIN_LIMIT_NS))
                    .ok_or_else(|| invalid("game audio pause cannot be rejoined"))?;
                let mut last = self.last_resume.lock()
                    .map_err(|_| invalid("game PCM resume stamp unavailable"))?;
                publish()?;
                *last = Some((generation, anchor));
                state.anchor = anchor;
                state.state = PcmSourceState::Current;
                Ok(())
            }
            // A reader may fence a newer episode between plan and commit.
            // Do not republish or treat the obsolete success as a fault.
            _ => Ok(()),
        }
    }

    #[cfg(test)]
    fn can_resume(&self,now:u64)->bool {
        self.state.lock().is_ok_and(|state|matches!(state.state,
            PcmSourceState::Paused{since,proved:true} if now.checked_sub(since).is_some_and(|age|age<=AUDIO_REJOIN_LIMIT_NS)))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn pause_within_limit(&self,now:u64)->bool {
        self.state.lock().is_ok_and(|state|matches!(state.state,
            PcmSourceState::Paused{since,..} if now.checked_sub(since).is_some_and(|age|age<=AUDIO_REJOIN_LIMIT_NS)))
    }

    #[cfg(test)]
    fn resume(&self,anchor:u64)->io::Result<()> {
        let mut state=self.state.lock().map_err(|_|invalid("game PCM source fence unavailable"))?;
        if !matches!(state.state,PcmSourceState::Paused{since,proved:true}
            if anchor.checked_sub(since).is_some_and(|age|age<=AUDIO_REJOIN_LIMIT_NS)) {
            return Err(invalid("game audio pause cannot be rejoined"));
        }
        // No polling, clock, I/O, or external code under this cache lock.
        // Only a successful, proved transition can publish its fixed stamp.
        *self.last_resume.lock().map_err(|_| invalid("game PCM resume stamp unavailable"))? =
            Some((state.generation, anchor));
        state.anchor=anchor;
        state.state=PcmSourceState::Current;
        Ok(())
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn retire_active_generation(&self,generation:u64)->io::Result<()> {
        let mut state=self.state.lock().map_err(|_|invalid("game PCM source fence unavailable"))?;
        if state.generation!=generation || state.state!=PcmSourceState::Current {
            return Err(io::ErrorKind::Interrupted.into());
        }
        state.state=PcmSourceState::Lost(None);
        Ok(())
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn superseded(&self,generation:u64)->bool {
        self.state.lock().is_ok_and(|state|
            generation<state.generation && matches!(state.state,PcmSourceState::Current|PcmSourceState::Paused{..}))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn admission(
        &self,
        already_admitted: bool,
    ) -> io::Result<std::sync::MutexGuard<'_, PcmSourceSnapshot>> {
        let state = self.state.lock().map_err(|_| invalid("game PCM source fence unavailable"))?;
        match state.state {
            PcmSourceState::Lost(reason) => Err(invalid(reason.unwrap_or("game PCM source generation was lost"))),
            PcmSourceState::Paused{..}=>Err(io::ErrorKind::WouldBlock.into()),
            PcmSourceState::Stopped if !already_admitted => Err(io::ErrorKind::Interrupted.into()),
            _ => Ok(state),
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn submit_generation<T>(&self,generation:u64,already_admitted:bool,write:impl FnOnce()->io::Result<T>)->io::Result<T> {
        let state=self.state.lock().map_err(|_|invalid("game PCM source fence unavailable"))?;
        // No stale packet, even if an ordinary cover raced a rejoin.
        if generation!=state.generation || matches!(state.state,PcmSourceState::Paused{..}) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match state.state {
            PcmSourceState::Lost(reason)=>Err(invalid(reason.unwrap_or("game PCM source generation was lost"))),
            PcmSourceState::Stopped if !already_admitted=>Err(io::ErrorKind::Interrupted.into()),
            _=>write(),
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn submit<T>(&self, already_admitted: bool, write: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        // Only private nonblocking PCM work or a watermark may run under
        // this gate. No device/graph probe, blocking I/O or join.
        let _state = self.admission(already_admitted)?;
        write()
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn observe<T>(&self, check: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        self.observe_generation(None,check)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn observe_generation<T>(&self,generation:Option<u64>,check:impl FnOnce()->io::Result<T>)->io::Result<T> {
        let mut state = self.admission(false)?;
        if generation.is_some_and(|generation|generation!=state.generation) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let result = check();
        // A hard error observed while current must win over ordinary Stop.
        // Latching after unlocking lets Stop slip between discovery and loss,
        // which would incorrectly allow an already admitted block to drain.
        if result.as_ref().is_err_and(|error| error.kind() != io::ErrorKind::Interrupted) {
            state.state = PcmSourceState::Lost(None);
        }
        result
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn finish_ordinary_stop<T>(
        &self,
        generation: u64,
        take: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let mut state = self.state.lock().map_err(|_| invalid("game PCM source fence unavailable"))?;
        match state.state {
            PcmSourceState::Lost(reason) => {
                return Err(invalid(reason.unwrap_or("game PCM source generation was lost")));
            }
            PcmSourceState::Paused { .. } => {
                state.state = PcmSourceState::Lost(None);
                return Err(io::ErrorKind::Interrupted.into());
            }
            PcmSourceState::Stopped => return Err(io::ErrorKind::Interrupted.into()),
            PcmSourceState::Current if state.generation != generation => {
                return Err(io::ErrorKind::Interrupted.into());
            }
            PcmSourceState::Current => {}
        }
        match take() {
            Ok(value) => {
                state.state = PcmSourceState::Stopped;
                Ok(value)
            }
            Err(error) => {
                state.state = if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::PermissionDenied
                ) {
                    PcmSourceState::Stopped
                } else {
                    PcmSourceState::Lost(None)
                };
                Err(error)
            }
        }
    }
}

#[cfg(test)]
pub(super) fn proved_rejoin_block_fixture(pause_ns:u64,anchor_ns:u64,now:u64,
    previous_generation:u64,proved_pause:bool,fresh_proof:bool)->Option<ProvedRejoinBlock> {
    let fence=PcmSourceFence::default();
    fence.pause(pause_ns,proved_pause,Some(0),||true).ok()?;
    fence.resume(anchor_ns).ok()?;
    fence.proved_rejoin_block(previous_generation,now,||fresh_proof)
}

// Exercise the expired feed decision with the real source/octet/clock gates and
// an in-memory reader and sink. The test schedules the *read-only* lock release.
#[cfg(test)]
pub(super) fn with_contended_rejoin_fixture<T>(pause: u64, anchor: u64, fresh: bool,
    run: impl FnOnce(
        &dyn Fn(u64, u64) -> RejoinSample,
        &mut dyn FnMut(),
        &mut dyn FnMut(ProvedRejoinBlock, u64, u64, &mut Vec<u8>) -> io::Result<TimestampedPcm>,
    ) -> T,
) -> T {
    let fence = PcmSourceFence::default();
    assert!(fence.pause(pause, true, Some(0), || true).unwrap());
    fence.resume(anchor).unwrap();
    let mut clock = SampleClock::after_drain(7, anchor).unwrap();
    let mut chunks = PcmChunks::for_layout(InputLayout::Stereo);
    std::thread::scope(|threads| {
        let (held, acquired) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let source = &fence;
        let reader = threads.spawn(move || source.readback_generation(false, || {
            held.send(()).unwrap();
            let _ = released.recv(); // Closing the sender also releases on test unwind.
            true
        }));
        acquired.recv().unwrap();
        let mut owner = Some((release, reader));
        let mut release_reader = || {
            if let Some((signal, reader)) = owner.take() {
                drop(signal);
                assert_eq!(reader.join().unwrap(), Ok(Some(1)));
            }
        };
        let result = run(&|generation, now| fence.sample_rejoin(generation, now, || fresh),
            &mut release_reader, &mut |proof, read_at, observed, sink| {
            assert!(read_at <= observed);
            let (generation, _) = fence.active_stamp()?.ok_or(io::ErrorKind::Interrupted)?;
            let mut bytes = &[0x35; CHUNK_BYTES][..];
            let step = fence.observe_generation(Some(generation),
                || clock.observe_read(7, read_at, || chunks.read_from(&mut bytes)))?;
            let PcmRead::Packet(mut pcm) = step else { panic!("complete synthetic block"); };
            let packet = fence.observe_generation(Some(generation),
                || clock.finish_live_read(7, generation, observed, Some(proof), &mut pcm))?;
            fence.submit_generation(generation, false, || {
                sink.extend_from_slice(&packet.pcm);
                Ok(())
            })?;
            Ok(packet)
        });
        release_reader();
        result
    })
}

struct Admission {
    key: Key,
    epoch: u64,
    owner: GamePlaybackOwner,
    still_current: Arc<dyn Fn() -> bool + Send + Sync>,
    manual_pcm:Option<Arc<ManualPcmFence>>,
    used: AtomicBool,
    stopped: AtomicBool,
    source_fence: PcmSourceFence,
    fault: Mutex<Option<&'static str>>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    route_evidence: evidence::Published,
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
    wake_fence: WakeFence,
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
    child: Mutex<Option<std::process::Child>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
    pcm: Mutex<linux::CaptureBuffer>,
}

impl Admission {
    fn current(&self, epoch: u64) -> bool {
        self.manual_pcm.as_ref().is_none_or(|gate|gate.live()) && self.authority_current(epoch)
    }
    fn stop_tail_current(&self)->bool{
        self.manual_pcm.as_ref().is_some_and(|gate|gate.tail_current())
            && self.authority_current(self.epoch)
    }
    fn authority_current(&self, epoch: u64)->bool{
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        if self.wake_fence.epoch != crate::odin_resume::recovery::global_wake_epoch() {
            return false;
        }
        epoch == self.epoch
            && !self.stopped.load(Ordering::Acquire)
            && (self.still_current)()
            && !self.stopped.load(Ordering::Acquire)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn require_live_probe(&self) -> io::Result<()> {
        if !self.authority_current(self.epoch) {
            return Err(self.error());
        }
        if let Some(gate) = &self.manual_pcm && !gate.live() {
            return Err(gate.closed_read_error());
        }
        Ok(())
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn monitor_tail_current(&self) -> bool {
        self.stop_tail_current()
            && !self.route_evidence.is_retired()
            // Paused, stopped, lost or poisoned are not eligible either.
            && self.source_fence.active_stamp().is_ok_and(|stamp| stamp.is_some())
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn handle_monitor_error(&self, error: &io::Error) {
        if error.get_ref().is_some_and(|cause| cause.is::<ManualLiveReadFenced>())
            && self.monitor_tail_current()
        {
            return; // Original evidence; finish_stop_tail still revalidates it.
        }
        if self.current(self.epoch) || self.stop_tail_current() {
            self.source_fence.retire(true);
        }
        self.stop("isolated game audio route changed, expired or went offline");
    }

    fn stop(&self, reason: &'static str) {
        // Retire before closing the private receiver. Its expected shutdown
        // must not be confused with a previously observed generation loss.
        self.source_fence.retire(false);
        if let Some(gate)=&self.manual_pcm{gate.retire();}
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
        self.route_evidence.retire();
        self.stopped.store(true, Ordering::Release);
        if let Ok(mut fault) = self.fault.lock() {
            fault.get_or_insert(reason);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        if let Ok(mut pcm) = self.pcm.lock() {
            pcm.purge();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        if let Some(mut child) = self.child.lock().ok().and_then(|mut c| c.take()) {
            // Kill only the private, process-owned receiver. PipeWire drops its
            // input ports and both links; do not unlink by recycled graph ID.
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn error(&self) -> io::Error {
        if let Some(reason) = self.source_fence.observed_reason() {
            return denied(reason);
        }
        self.authority_error()
    }

    fn authority_error(&self) -> io::Error {
        denied(
            self.fault
                .lock()
                .ok()
                .and_then(|v| *v)
                .unwrap_or("game audio is no longer authorized"),
        )
    }
}

impl RecordingAudioReceipt {
    pub(crate) fn confirm<S: RecordingAudioScope + ?Sized>(
        scope: &S,
        epoch: u64,
        owner: GamePlaybackOwner,
        explicitly_allowed: bool,
        still_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> io::Result<Self> {
        Self::confirm_with_manual_fence(scope,epoch,owner,explicitly_allowed,still_current,None)
    }

    pub(crate) fn confirm_with_manual_fence<S:RecordingAudioScope+?Sized>(
        scope:&S,epoch:u64,owner:GamePlaybackOwner,explicitly_allowed:bool,
        still_current:Arc<dyn Fn()->bool+Send+Sync>,manual_pcm:Option<Arc<ManualPcmFence>>,
    )->io::Result<Self>{
        if !explicitly_allowed || epoch==0 || !still_current()
            || manual_pcm.as_ref().is_some_and(|gate|!gate.live()) {
            return Err(denied("game audio needs a current, explicit confirmation"));
        }
        Ok(Self(Arc::new(Admission {
            key: Key::from_scope(scope)?,
            epoch,
            owner,
            still_current,
            manual_pcm,
            used: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            source_fence: PcmSourceFence::default(),
            fault: Mutex::new(None),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
            route_evidence: evidence::Published::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
            wake_fence: WakeFence::current()?,
            #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
            child: Mutex::new(None),
            #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
            pcm: Mutex::new(linux::CaptureBuffer::default()),
        })))
    }

    pub(crate) fn revoke(&self) {
        self.0.stop("game audio confirmation revoked");
    }
}

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn live_process_birth(stat: &str, pid: u32) -> Option<u64> {
    let (head, fields) = stat.rsplit_once(") ")?;
    if head.split_once(" (")?.0.parse::<u32>().ok()? != pid { return None; }
    let mut fields = fields.split_ascii_whitespace();
    if matches!(fields.next()?, "Z" | "X" | "x") { return None; }
    fields.nth(18)?.parse::<u64>().ok().filter(|n| *n != 0)
}

pub(crate) struct TimestampedPcm {
    pub(crate) epoch: u64,
    // Private monotonic receiver episode, independent of game capture epoch.
    pub(super) source_generation:u64,
    /// CLOCK_MONOTONIC nanoseconds, sample-clocked from the verified drain.
    /// This is not a hardware PTS or proof of video/audio sync.
    pub(crate) pts_ns: u64,
    pub(crate) pcm: Vec<u8>,
}

impl TimestampedPcm {
    pub(crate) fn end_ns(&self)->Option<u64> {
        if self.pcm.is_empty() || self.pcm.len()%FRAME_BYTES!=0 { return None; }
        self.pts_ns.checked_add(pcm_frames_ns(self.pcm.len() / FRAME_BYTES)?)
    }
}

#[cfg(any(
    test,
    all(target_os = "linux", target_arch = "aarch64", target_endian = "little")
))]
struct SampleClock {
    epoch: u64,
    next_pts_ns: u64,
    last_observed_ns: u64,
    first: bool,
    retired: bool,
}

#[cfg(any(
    test,
    all(target_os = "linux", target_arch = "aarch64", target_endian = "little")
))]
impl SampleClock {
    fn after_drain(epoch:u64, at:u64)->io::Result<Self> {
        if epoch==0 || at==0 { return Err(invalid("missing scoped PCM drain clock")); }
        Ok(Self {
            epoch, next_pts_ns: at, last_observed_ns: at, first: true, retired: false,
        })
    }

    fn drift_limit(&self) -> u64 {
        if self.first { MAX_FIRST_CLOCK_DRIFT_NS } else { MAX_CLOCK_DRIFT_NS }
    }

    fn end_for_bytes(&self, bytes: usize) -> Option<u64> {
        self.next_pts_ns.checked_add(pcm_frames_ns(bytes / FRAME_BYTES)?)
    }

    fn clock_order_is_current(&self, epoch: u64, now_ns: u64) -> bool {
        !self.retired && epoch == self.epoch && now_ns >= self.last_observed_ns
    }

    fn retire(&mut self) {
        self.retired = true;
    }

    fn retire_at(&mut self, epoch: u64, now_ns: u64) -> io::Result<()> {
        let valid = self.clock_order_is_current(epoch, now_ns)
            && now_ns.abs_diff(self.next_pts_ns) <= self.drift_limit();
        self.retired = true;
        if !valid {
            return Err(invalid("game audio clock discontinuity at PCM stop"));
        }
        self.last_observed_ns = now_ns;
        Ok(())
    }

    fn wait_for_more(&mut self, epoch: u64, now_ns: u64, buffered: usize) -> io::Result<()> {
        // EAGAIN means the missing part isn't in the pipe at this observation.
        // Compare with the complete frames actually held, not the hypothetical
        // end of a full block. Once missed, a burst cannot close this gap.
        if !self.clock_order_is_current(epoch,now_ns) || buffered>=CHUNK_BYTES {
            self.retired=true;
            return Err(invalid("game audio clock discontinuity before PCM read"));
        }
        if !self.end_for_bytes(buffered)
            .is_some_and(|end|now_ns.saturating_sub(end)<=self.drift_limit()) {
            self.retired=true;
            // An actual idle observation may request a bounded, fresh graph
            // proof. This clock is still permanently retired; no old block
            // or late burst can resume its expected timestamp.
            return Err(io::Error::new(io::ErrorKind::TimedOut,"game audio pipe stalled across its sample clock"));
        }
        self.last_observed_ns = now_ns;
        Ok(())
    }

    fn observe_read(
        &mut self,
        epoch: u64,
        now_ns: u64,
        read: impl FnOnce() -> io::Result<PcmRead>,
    ) -> io::Result<PcmRead> {
        // Observe the clock even for a partial read or EINTR. Otherwise
        // a short rollback can disappear before the next full block.
        if !self.clock_order_is_current(epoch, now_ns) {
            self.retired = true;
            return Err(invalid("game audio clock discontinuity before PCM read"));
        }
        self.last_observed_ns = now_ns;
        let mut step = read()?;
        if let PcmRead::Empty(buffered) = &step {
            self.wait_for_more(epoch, now_ns, *buffered)?;
        } else if !self.end_for_bytes(CHUNK_BYTES)
            .is_some_and(|end|now_ns.saturating_sub(end)<=self.drift_limit())
        {
            // Even a complete packet could no longer meet this old clock.
            // Positive/partial/EINTR progress is not proof of an idle pipe,
            // so it must not masquerade as the bounded graph-pause recovery.
            self.retired=true;
            if let PcmRead::Packet(pcm)=&mut step {pcm.fill(0);}
            return Err(invalid("game audio clock discontinuity during PCM read"));
        }
        Ok(step)
    }

    fn commit_packet(
        &mut self,
        epoch: u64,
        now_ns: u64,
        mut pcm: Vec<u8>,
        allow_partial: bool,
    ) -> io::Result<TimestampedPcm> {
        let pts_ns = self.next_pts_ns;
        let len_ok = if allow_partial {
            !pcm.is_empty() && pcm.len() < CHUNK_BYTES && pcm.len() % FRAME_BYTES == 0
        } else {
            pcm.len() == CHUNK_BYTES
        };
        let end = len_ok
            .then(|| self.end_for_bytes(pcm.len()))
            .flatten()
            .filter(|end| {
                self.clock_order_is_current(epoch, now_ns)
                    && *end > pts_ns
                    && now_ns >= pts_ns
                    && now_ns.abs_diff(*end) <= self.drift_limit()
            });
        let Some(end) = end else {
            self.retired = true;
            pcm.fill(0);
            return Err(invalid("game audio clock discontinuity or invalid stereo PCM block"));
        };
        self.next_pts_ns = end;
        self.last_observed_ns = now_ns;
        self.first = false;
        if allow_partial {
            // A stop-edge partial block is terminal: no further packet can
            // follow it or accumulate sub-nanosecond frame rounding.
            self.retired = true;
        }
        Ok(TimestampedPcm { epoch, source_generation: 0, pts_ns, pcm })
    }

    fn packet(&mut self, epoch: u64, now_ns: u64, pcm: Vec<u8>) -> io::Result<TimestampedPcm> {
        self.commit_packet(epoch, now_ns, pcm, false)
    }


    fn check_rejoin_read(
        &mut self, generation: u64, observed_ns: u64, rejoin: Option<ProvedRejoinBlock>,
    ) -> io::Result<()> {
        if let Some(proof) = rejoin {
            if !self.first || generation != proof.generation || self.next_pts_ns != proof.anchor_ns {
                return Err(invalid("stale PCM rejoin window"));
            }
            if observed_ns >= proof.deadline_ns {
                self.retired = true;
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        Ok(())
    }

    /// Called while the existing source generation lock is held. An obsolete
    /// first-block proof cannot consume any bytes of a later receiver episode.
    /// Expiry of the proof itself is terminal, not EAGAIN/stall recovery.
    fn read_live_step(
        &mut self, epoch: u64, generation: u64, observed_ns: u64,
        rejoin: Option<ProvedRejoinBlock>, read: impl FnOnce() -> io::Result<PcmRead>,
    ) -> io::Result<PcmRead> {
        self.check_rejoin_read(generation, observed_ns, rejoin)?;
        match self.observe_read(epoch, observed_ns, read) {
            Err(error) if error.kind()==io::ErrorKind::TimedOut && self.retired=>Ok(PcmRead::Stalled),
            result=>result,
        }
    }

    // Sampled by delivery_time AFTER read_step, while the caller still has
    // to prove this generation is current. A read started before the cutoff
    // can finish on its far side. Later video backpressure is unrelated.
    fn finish_live_read(
        &mut self, epoch: u64, generation: u64, observed_ns: u64,
        rejoin: Option<ProvedRejoinBlock>, pcm: &mut Vec<u8>,
    ) -> io::Result<TimestampedPcm> {
        self.check_rejoin_read(generation, observed_ns, rejoin)
            .inspect_err(|_| pcm.fill(0))?;
        let mut packet = self.packet(epoch, observed_ns, std::mem::take(pcm))?;
        packet.source_generation = generation;
        Ok(packet)
    }

    fn finish_tail(&mut self, epoch: u64, now_ns: u64, pcm: Vec<u8>) -> io::Result<TimestampedPcm> {
        self.commit_packet(epoch, now_ns, pcm, true)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
enum PcmRead {
    Partial,
    Interrupted,
    Empty(usize),
    // Only the live reader constructs this after SampleClock retired on
    // a genuine over-budget empty read; not EOF or a generic I/O failure.
    Stalled,
    Packet(Vec<u8>),
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
#[derive(Default)]
struct PcmChunks(Vec<u8>, InputLayout);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
impl PcmChunks {
    fn for_layout(layout: InputLayout) -> Self {
        Self(Vec::with_capacity(layout.chunk_bytes()), layout)
    }

    fn clear(&mut self) {
        self.0.fill(0);
        self.0.clear();
    }

    fn into_stereo(layout: InputLayout, mut input: Vec<u8>) -> Vec<u8> {
        let aligned = layout.complete_raw_bytes(input.len());
        match layout {
            InputLayout::Mono => {
                // The proven private mono pipe provides one actual
                // S16LE sample per frame. Duplicate bytes unchanged;
                // never treat a missing stereo side as a sample.
                let frames = aligned / layout.frame_bytes();
                let mut stereo = Vec::with_capacity(frames * FRAME_BYTES);
                for sample in input[..aligned].chunks_exact(2) {
                    stereo.extend_from_slice(sample);
                    stereo.extend_from_slice(sample);
                }
                input.fill(0);
                stereo
            }
            InputLayout::Stereo => {
                input[aligned..].fill(0);
                input.truncate(aligned);
                input
            }
        }
    }

    // Drain only complete input frames already buffered before an ordinary
    // stop. Trailing sub-frame bytes are scrubbed and dropped without silence.
    fn take_stop_tail(&mut self) -> Option<Vec<u8>> {
        let limit = self.1.chunk_bytes();
        if self.0.len() >= limit {
            self.clear();
            return None;
        }
        let aligned = self.1.complete_raw_bytes(self.0.len());
        if aligned == 0 {
            self.clear();
            return None;
        }
        let input = std::mem::take(&mut self.0);
        let stereo = Self::into_stereo(self.1, input);
        (!stereo.is_empty()).then_some(stereo)
    }

    fn read_from(&mut self, reader: &mut impl io::Read) -> io::Result<PcmRead> {
        let mut bytes = [0; CHUNK_BYTES];
        let limit = self.1.chunk_bytes();
        if self.0.len() >= limit {
            self.clear();
            return Err(invalid("invalid isolated PCM receiver buffer"));
        }
        let remaining = limit - self.0.len();
        match reader.read(&mut bytes[..remaining]) {
            Ok(0) => {
                self.clear();
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "isolated PipeWire receiver ended"))
            }
            Ok(n) => {
                self.0.extend_from_slice(&bytes[..n]);
                Ok(if self.0.len() == limit {
                    let input = std::mem::replace(&mut self.0, Vec::with_capacity(limit));
                    PcmRead::Packet(Self::into_stereo(self.1, input))
                } else {
                    PcmRead::Partial
                })
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(PcmRead::Interrupted),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock =>
                Ok(PcmRead::Empty(self.1.buffered_stereo_bytes(self.0.len()))),
            Err(e) => {
                self.clear();
                Err(e)
            }
        }
    }
}

// Read-only, tied to this specific audio admission, never an error from
// command output or another game. No authority can be obtained from it.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
pub(super) struct PlaybackLossReadback(Arc<Admission>);

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl PlaybackLossReadback {
    pub(super) fn reason(&self) -> Option<&'static str> {
        self.0.source_fence.observed_reason()
    }

    // Read-only, nonblocking continuity witness for the already-owned replay
    // ledger. Ordinary cover may inspect an existing complete stopped episode;
    // it cannot use this value to read or authorize any new PCM.
    pub(super) fn continuity_generation(&self,allow_stopped:bool)->Option<u64> {
        self.generation_or_loss(allow_stopped).ok().flatten()
    }

    pub(super) fn rebuilding(&self) -> bool {
        #[cfg(target_endian = "little")]
        {
            if self.0.stopped.load(Ordering::Acquire) { return false; }
            let Ok(now)=mono_ns() else { return false; };
            self.0.source_fence.rebuilding(now, || evidence::fresh(self.0.route_evidence.load(),now))
        }
        #[cfg(not(target_endian = "little"))]
        { false }
    }

    pub(super) fn generation_or_loss(&self, allow_stopped: bool) -> Result<Option<u64>, &'static str> {
        self.0.source_fence.readback_generation(allow_stopped, || {
            #[cfg(target_endian = "little")]
            {
                !self.0.stopped.load(Ordering::Acquire)
                    && mono_ns().is_ok_and(|now| evidence::fresh(self.0.route_evidence.load(), now))
            }
            #[cfg(not(target_endian = "little"))]
            { true }
        })
    }
}

pub(crate) struct GameAudio {
    grant: Arc<Admission>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
    backend: linux::Backend,
}

pub(crate) fn open<S: RecordingAudioScope + ?Sized>(
    scope: &S,
    epoch: u64,
    receipt: &RecordingAudioReceipt,
) -> io::Result<GameAudio> {
    let grant = &receipt.0;
    if Key::from_scope(scope)? != grant.key || !grant.current(epoch) {
        return Err(denied(
            "game audio confirmation does not match this recording",
        ));
    }
    if grant.used.swap(true, Ordering::AcqRel) {
        return Err(denied("game audio confirmation has already been consumed"));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
    {
        match linux::Backend::open(grant.clone()) {
            Ok(backend) => Ok(GameAudio {
                grant: grant.clone(),
                backend,
            }),
            Err(error) => {
                grant.stop("isolated game audio could not be opened");
                Err(error)
            }
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "isolated PipeWire capture unavailable",
    ))
}

impl GameAudio {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn playback_loss_readback(&self) -> PlaybackLossReadback {
        PlaybackLossReadback(self.grant.clone())
    }

    pub(crate) fn is_current(&self, epoch: u64) -> bool {
        if !self.grant.current(epoch) {
            if epoch==self.grant.epoch && self.grant.stop_tail_current(){return false;}
            self.grant.stop("game audio scope, capture epoch or wake generation changed");
            return false;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        if let Err(error) = linux::delivery_time(&self.grant) {
            // Stop may have won inside the live proof, not only before it.
            // Never tear down an otherwise-valid explicitly fenced tail.
            if error.get_ref().is_some_and(|cause| cause.is::<ManualLiveReadFenced>())
                && self.grant.monitor_tail_current() { return false; }
            // A pause only suspends PCM admission; it is not a new game
            // authorization. The same owner/wake proof must still be live.
            if matches!(error.kind(),io::ErrorKind::WouldBlock|io::ErrorKind::Interrupted)
                && linux::pause_current(&self.grant).is_ok() {return true;}
            self.grant.stop(delivery::stop_reason(&error));
            return false;
        }
        true
    }

    // Sample the actual admission-local proof, not a display status or a
    // stale packet. Authorization is checked outside the source mutex both
    // before and after the nonblocking readback. All actual reads/writes still
    // pass the original authority, freshness and generation fences.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn proved_rejoin_block(&self,epoch:u64,previous_generation:u64,now:u64)
        ->RejoinSample {
        #[cfg(target_endian = "little")]
        {
            if !self.grant.current(epoch) { return RejoinSample::Unproved; }
            let sample=self.grant.source_fence.sample_rejoin(previous_generation,now,||
                !self.grant.stopped.load(Ordering::Acquire)
                    && evidence::fresh(self.grant.route_evidence.load(),now));
            if self.grant.current(epoch) { sample } else { RejoinSample::Unproved }
        }
        #[cfg(not(target_endian = "little"))]
        {let _=(epoch,previous_generation,now);RejoinSample::Unproved}
    }

    pub(super) fn next_pcm(&mut self, deadline: Instant, rejoin: Option<ProvedRejoinBlock>) -> io::Result<Option<TimestampedPcm>> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        {
            match self.backend.next(&self.grant, deadline, rejoin) {
                Ok(packet) => Ok(packet),
                Err(error) if matches!(error.kind(),io::ErrorKind::PermissionDenied|io::ErrorKind::Interrupted)
                    && self.grant.stop_tail_current()
                    && self.grant.source_fence.active_stamp().is_ok_and(|stamp|stamp.is_some())=>Ok(None),
                Err(error) if matches!(error.kind(),io::ErrorKind::WouldBlock|io::ErrorKind::Interrupted)
                    && linux::pause_current(&self.grant).is_ok()=>Ok(None),
                Err(error) => {
                    self.grant.stop(delivery::stop_reason(&error));
                    Err(error)
                }
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
        {
            let _ = (deadline, rejoin);
            if !self.is_current(self.grant.epoch) {
                return Err(self.grant.error());
            }
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "isolated PipeWire capture unavailable",
            ))
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn stop_tail_current(&self)->bool {self.grant.stop_tail_current()}

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn finish_stop_tail(&mut self) -> io::Result<Option<TimestampedPcm>> {
        #[cfg(target_endian = "little")]
        {
            if !self.grant.stop_tail_current(){return Err(self.grant.error());}
            // The monitor may still be unwinding a pre-fence probe. Do not
            // let it refresh proof or race a completed buffered-tail claim.
            self.backend.join_monitor();
            match self.backend.finish_stop_tail(&self.grant) {
                Ok(packet) => Ok(packet),
                Err(error) => {
                    self.grant.stop(delivery::stop_reason(&error));
                    Err(error)
                }
            }
        }
        #[cfg(not(target_endian = "little"))]
        {
            let _ = self;
            Ok(None)
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn submit_if_source_unbroken<T>(
        &self,
        source_generation:u64,
        already_admitted: bool,
        write: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        self.grant.source_fence.submit_generation(source_generation,already_admitted,write)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn superseded_packet(&self,source_generation:u64)->bool {
        self.grant.current(self.grant.epoch) && self.grant.source_fence.superseded(source_generation)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn source_lost(&self) -> bool {
        self.grant.source_fence.lost()
    }

    pub(crate) fn revoke(&mut self) {
        self.grant.stop("game audio revoked by recording owner");
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        self.backend.join_monitor();
    }
}

impl Drop for GameAudio {
    fn drop(&mut self) {
        self.revoke();
    }
}

// Pure checks are also compiled for offline Windows unit fixtures. No default
// source, wall-clock/sample fallback, or PCM payloads in graph inspection.
#[cfg(any(
    test,
    all(target_os = "linux", target_arch = "aarch64", target_endian = "little")
))]
mod graph {
    use super::*;
    use serde_json::Value;

    pub(super) const MAX_DUMP: usize = 4 * 1024 * 1024;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Ports {
        pub(super) node: u32,
        serial: u64,
        client_serial: u64,
        pub(super) ids: [u32; 2],
        port_serials: [u64; 2],
        pub(super) layout: InputLayout,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct MonoFormat {
        format: String,
        rate: u32,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum SourceFormat {
        Mono(MonoFormat),
        StereoRate(u32),
    }

    pub(super) struct CheckedLinks {
        pub(super) serials: [u64; 2],
        all_active: bool,
    }

    impl CheckedLinks {
        pub(super) fn require_active(&self, pinned: [u64; 2]) -> io::Result<()> {
            if self.serials != pinned {
                return Err(denied("game audio route generation changed"));
            }
            if !self.all_active {
                // Paused is valid while installing the private links, but
                // cannot prove continuity of an authorized PCM stream.
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "isolated game audio links are paused",
                ));
            }
            Ok(())
        }
    }

    pub(super) struct Graph(Vec<Value>);

    fn num(v: &Value) -> Option<u64> {
        v.as_u64().or_else(|| v.as_str()?.parse().ok())
    }

    fn id(v: &Value) -> Option<u32> {
        u32::try_from(num(v)?).ok()
    }

    fn serial(v: &Value) -> Option<u64> {
        num(v).filter(|n| *n != 0)
    }

    fn props(entry: &Value) -> &Value {
        &entry["info"]["props"]
    }

    fn kind(entry: &Value, suffix: &str) -> bool {
        entry["type"]
            .as_str()
            .and_then(|s| s.strip_prefix("PipeWire:Interface:"))
            == Some(suffix)
    }

    fn prop_bool(entry: &Value, key: &str, expected: bool) -> bool {
        let value = &props(entry)[key];
        value.as_bool() == Some(expected)
            || value.as_str() == Some(if expected { "true" } else { "false" })
    }

    impl Graph {
        pub(super) fn parse(raw: &[u8]) -> io::Result<Self> {
            if raw.len() > MAX_DUMP {
                return Err(invalid("PipeWire graph exceeds limit"));
            }
            let entries: Vec<Value> =
                serde_json::from_slice(raw).map_err(|_| invalid("invalid PipeWire graph reply"))?;
            let mut seen = std::collections::HashSet::new();
            if entries.len() > 32_768
                || !entries
                    .iter()
                    .all(|e| id(&e["id"]).is_some_and(|n| seen.insert(n)))
            {
                return Err(invalid("ambiguous PipeWire object IDs"));
            }
            Ok(Self(entries))
        }

        fn client(&self, node: &Value) -> Option<&Value> {
            let client_id = id(&props(node)["client.id"])?;
            self.0
                .iter()
                .find(|e| kind(e, "Client") && id(&e["id"]) == Some(client_id))
        }

        // Only a negotiated current Format is proof. A capability list
        // (EnumFormat), channel property alone or a node label is not.
        // PW graph JSON uses raw audio position, channels, format and rate.
        fn mono_position(v: &Value) -> bool {
            if let Some(a) = v.as_array() {
                a.len() == 1 && a[0].as_str() == Some("MONO")
            } else {
                v.as_str().is_some_and(|s| s.trim() == "MONO" || s.trim() == "[ MONO ]"
                    || s.trim() == "[MONO]")
            }
        }

        fn pinned_node(&self, port: Ports) -> io::Result<&Value> {
            self.0.iter().find(|e| kind(e, "Node") && id(&e["id"]) == Some(port.node)
                && serial(&props(e)["object.serial"]) == Some(port.serial))
                .ok_or_else(|| denied("audio node generation changed"))
        }

        // The receiver writes a fixed-rate byte stream. A negotiated raw
        // rate is an endpoint witness, not a replacement sample clock.
        // Some FL/FR graphs expose ports but no current raw Format. Keep
        // that contract without consulting EnumFormat, node.rate or latency.
        fn stereo_rate(&self, port: Ports) -> io::Result<Option<u32>> {
            let current = &self.pinned_node(port)?["info"]["params"]["Format"];
            if current.is_null() {
                return Ok(None);
            }
            let raw = match current.as_array().map(Vec::as_slice) {
                Some([]) => return Ok(None),
                Some([one]) => one,
                _ => return Err(denied("ambiguous current stereo format")),
            };
            if raw["mediaType"].as_str() != Some("audio")
                || raw["mediaSubtype"].as_str() != Some("raw") || raw["rate"].is_null() {
                return Ok(None);
            }
            let rate = id(&raw["rate"]).filter(|r| (1..=768_000).contains(r))
                .ok_or_else(|| denied("current stereo sample rate unverified"))?;
            Ok(Some(rate))
        }

        fn mono_format(&self, port: Ports) -> io::Result<MonoFormat> {
            if port.layout != InputLayout::Mono {
                return Err(denied("current audio layout is not mono"));
            }
            let node = self.pinned_node(port)?;
            let info = &node["info"];
            let advertised = &props(node)["audio.position"];
            let advertised_count = &props(node)["audio.channels"];
            if (!advertised.is_null() && !Self::mono_position(advertised))
                || (!advertised_count.is_null() && num(advertised_count) != Some(1)) {
                return Err(denied("mono advertised layout contradicts the isolated port"));
            }
            let negotiated = &info["params"]["Format"];
            let formats = negotiated.as_array().ok_or_else(|| {
                if negotiated.is_null() {
                    io::Error::new(io::ErrorKind::WouldBlock, "current mono format not yet available")
                } else { invalid("malformed current mono format") }
            })?;
            if formats.is_empty() {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "current mono format not yet available"));
            }
            if formats.len() != 1 {
                return Err(denied("ambiguous current mono format"));
            }
            let f = &formats[0];
            let Some(rate) = id(&f["rate"]).filter(|r| (1..=768_000).contains(r)) else {
                return Err(denied("current mono rate unverified"));
            };
            // Source encodings come from the actual negotiated scalar
            // format, not requested pw-cat arguments. The receiver below
            // must specifically expose S16LE at the fixed PCM rate.
            let Some(format) = f["format"].as_str().filter(|format| matches!(*format,
                "S16LE" | "S16" | "S16P" | "S24LE" | "S24_32LE" | "S32LE" | "S32P" |
                "F32LE" | "F32" | "F32P" | "F64LE" | "F64P" | "U8")) else {
                return Err(denied("current mono sample format unverified"));
            };
            if f["mediaType"].as_str() != Some("audio") || f["mediaSubtype"].as_str() != Some("raw")
                || num(&f["channels"]) != Some(1) || !Self::mono_position(&f["position"]) {
                return Err(denied("current mono raw layout unverified"));
            }
            Ok(MonoFormat { format: format.to_owned(), rate })
        }

        pub(super) fn source_format(&self, source: Ports) -> io::Result<Option<SourceFormat>> {
            match source.layout {
                InputLayout::Stereo => Ok(self.stereo_rate(source)?.map(SourceFormat::StereoRate)),
                InputLayout::Mono => Ok(Some(SourceFormat::Mono(self.mono_format(source)?))),
            }
        }

        // Only before initial proof/drain may a previously unknown stereo
        // format become known. A captured pin cannot change or disappear.
        pub(super) fn pin_setup_format(&self, source: Ports, pinned: &mut Option<SourceFormat>) -> io::Result<()> {
            let observed = self.source_format(source)?;
            if pinned.is_some() && observed != *pinned {
                return Err(denied("game audio source format changed"));
            }
            *pinned = observed;
            Ok(())
        }

        pub(super) fn check_receiver_format(&self, dest: Ports) -> io::Result<()> {
            if dest.layout == InputLayout::Mono {
                let current = self.mono_format(dest)?;
                if current.format != "S16LE" || u64::from(current.rate) != SAMPLE_RATE {
                    return Err(denied("private mono receiver PCM format changed or unverified"));
                }
            } else if self.stereo_rate(dest)?.is_some_and(|rate| u64::from(rate) != SAMPLE_RATE) {
                return Err(denied("private stereo receiver PCM rate changed"));
            }
            Ok(())
        }

        fn audio_ports(&self, node: &Value, client: &Value, output: bool) -> io::Result<Ports> {
            let n = id(&node["id"]).ok_or_else(|| invalid("missing PipeWire node identity"))?;
            let mut channels = [None, None];
            let mut mono = None;
            let mut other_direction = false;
            let (short, long) = if output {
                ("out", "output")
            } else {
                ("in", "input")
            };
            for p in self
                .0
                .iter()
                .filter(|e| kind(e, "Port") && id(&props(e)["node.id"]) == Some(n))
            {
                let info_dir = p["info"]["direction"].as_str();
                let prop_dir = props(p)["port.direction"].as_str();
                if info_dir.is_none() && prop_dir.is_none() {
                    return Err(invalid("PipeWire port direction unavailable"));
                }
                if let (Some(i), Some(j)) = (info_dir, prop_dir)
                    && !matches!((i, j), ("output", "out") | ("input", "in"))
                {
                    return Err(invalid("conflicting PipeWire port directions"));
                }
                if info_dir != Some(long) && prop_dir != Some(short) {
                    other_direction = true;
                    continue;
                }
                let candidate = id(&p["id"])
                    .zip(serial(&props(p)["object.serial"]))
                    .ok_or_else(|| invalid("missing PipeWire port generation"))?;
                let slot = match props(p)["audio.channel"].as_str() {
                    Some("FL") => &mut channels[0],
                    Some("FR") => &mut channels[1],
                    Some("MONO") => &mut mono,
                    _ => return Err(invalid("isolated game audio layout unsupported")),
                };
                if slot.replace(candidate).is_some() {
                    return Err(invalid("ambiguous PipeWire channel"));
                }
            }
            let (layout, ids, port_serials) = match (channels, mono) {
                ([Some((left, ls)), Some((right, rs))], None) if ls != rs =>
                    (InputLayout::Stereo, [left, right], [ls, rs]),
                ([None, None], Some((only, generation))) if only != 0 && !other_direction =>
                    (InputLayout::Mono, [only, 0], [generation, 0]),
                _ => return Err(invalid("isolated audio ports are unavailable or ambiguous")),
            };
            let node_serial = serial(&props(node)["object.serial"])
                .ok_or_else(|| invalid("missing PipeWire node generation"))?;
            let client_serial = serial(&props(client)["object.serial"])
                .ok_or_else(|| invalid("missing PipeWire client generation"))?;
            // Both layouts rely on the same globally unique generation proof.
            // The unused mono array slot is only padding, never an identity.
            if [node_serial, client_serial].into_iter()
                .chain(port_serials[..layout.channels()].iter().copied())
                .any(|generation| self.0.iter().filter(|e|
                    serial(&props(e)["object.serial"]) == Some(generation)).count() != 1) {
                return Err(denied("ambiguous isolated audio endpoint generation"));
            }
            Ok(Ports {
                node: n,
                serial: node_serial,
                client_serial,
                ids,
                port_serials,
                layout,
            })
        }

        pub(super) fn playback(&self, pid: u32, uid: u32, pulse_serial: u64) -> io::Result<Ports> {
            let mut candidates = self.0.iter().filter_map(|node| {
                if !kind(node, "Node")
                    || props(node)["media.class"].as_str() != Some("Stream/Output/Audio")
                {
                    return None;
                }
                let client = self.client(node)?;
                // Server-stamped peer credentials, never application labels or
                // a client-provided application.process.id.
                (id(&props(client)["pipewire.sec.pid"]) == Some(pid)
                    && id(&props(client)["pipewire.sec.uid"]) == Some(uid))
                .then_some((node, client))
            });
            let (node, client) = candidates
                .next()
                .ok_or_else(|| denied("no verified game playback node"))?;
            if candidates.next().is_some()
                || serial(&props(node)["object.serial"]) != Some(pulse_serial)
                || self
                    .0
                    .iter()
                    .filter(|e| {
                        kind(e, "Node") && serial(&props(e)["object.serial"]) == Some(pulse_serial)
                    })
                    .count()
                    != 1
                || prop_bool(node, "stream.capture.sink", true)
            {
                return Err(denied("game playback identity is ambiguous or changed"));
            }
            let source = self.audio_ports(node, client, true)?;
            self.source_format(source)?; // MONO label alone is never enough.
            Ok(source)
        }

        pub(super) fn receiver(&self, pid: u32, uid: u32, name: &str) -> io::Result<Ports> {
            let mut matching = self
                .0
                .iter()
                .filter(|e| kind(e, "Node") && props(e)["node.name"].as_str() == Some(name));
            let node = matching.next().ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "private receiver not yet present")
            })?;
            let client = self
                .client(node)
                .ok_or_else(|| denied("private receiver has no authenticated client"))?;
            if matching.next().is_some()
                || props(node)["media.class"].as_str() != Some("Stream/Input/Audio")
                || id(&props(client)["pipewire.sec.pid"]) != Some(pid)
                || id(&props(client)["pipewire.sec.uid"]) != Some(uid)
                || !prop_bool(node, "node.autoconnect", false)
                || !prop_bool(node, "node.dont-fallback", true)
                || !prop_bool(node, "node.dont-reconnect", true)
                || !prop_bool(node, "node.dont-move", true)
                || prop_bool(node, "stream.capture.sink", true)
            {
                return Err(denied("PipeWire receiver is not isolated"));
            }
            let dest = self.audio_ports(node, client, false)?;
            if dest.layout == InputLayout::Mono && self.0.iter().filter(|e| {
                kind(e, "Node") && props(e)["media.class"].as_str().is_some_and(|s| s.starts_with("Stream/"))
                    && self.client(e).is_some_and(|other|
                        id(&props(other)["pipewire.sec.pid"]) == Some(pid)
                            && id(&props(other)["pipewire.sec.uid"]) == Some(uid))
            }).count() != 1 {
                return Err(denied("private mono receiver has ambiguous stream ownership"));
            }
            Ok(dest)
        }

        pub(super) fn check_links(
            &self,
            source: Ports,
            dest: Ports,
            required: usize,
        ) -> io::Result<CheckedLinks> {
            let count = dest.layout.channels();
            if source.layout != dest.layout || required > count || source.node == dest.node {
                return Err(denied("isolated audio layouts or node identity disagree"));
            }
            let mut verified = [0; 2];
            let mut all_active = required == count;
            for link in self.0.iter().filter(|e| kind(e, "Link")) {
                let info = &link["info"];
                let input_port = id(&info["input-port-id"]);
                let output_port = id(&info["output-port-id"]);
                if id(&info["input-node-id"]) != Some(dest.node)
                    && !dest.ids[..count].iter().any(|port| Some(*port) == input_port || Some(*port) == output_port)
                    && id(&info["output-node-id"]) != Some(dest.node)
                {
                    continue;
                }
                let index = dest
                    .ids[..count]
                    .iter()
                    .position(|port| Some(*port) == input_port)
                    .ok_or_else(|| denied("unexpected link on private receiver"))?;
                let state = info["state"].as_str();
                if index >= required
                    || verified[index] != 0
                    || id(&info["input-node-id"]) != Some(dest.node)
                    || id(&info["output-node-id"]) != Some(source.node)
                    || output_port != Some(source.ids[index])
                    || serial(&props(link)["object.serial"]).is_none()
                    || !matches!(state, Some("active" | "paused"))
                {
                    return Err(denied("private receiver linked to another stream"));
                }
                verified[index] = serial(&props(link)["object.serial"]).unwrap_or(0);
                all_active &= state == Some("active");
            }
            if required == 2 && verified[0] != 0 && verified[0] == verified[1] {
                return Err(denied("ambiguous private audio link generation"));
            }
            if verified.into_iter().filter(|v| *v != 0).count() != required {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "private audio links incomplete",
                ));
            }
            // Check every proved link serial against the complete graph, during
            // both incremental installation and live continuity verification.
            if verified.into_iter().filter(|v| *v != 0).any(|generation|
                self.0.iter().filter(|e| serial(&props(e)["object.serial"]) == Some(generation))
                    .count() != 1) {
                return Err(denied("ambiguous isolated audio link generation"));
            }
            Ok(CheckedLinks {
                serials: verified,
                all_active,
            })
        }

        // A false result is *only* the explicit paused state on the exact
        // original source/dest/link serials with still-valid formats. Missing,
        // reconnected, ambiguous or format-unknown objects remain errors.
        pub(super) fn check_pinned_format_state(
            &self,source:Ports,dest:Ports,format:Option<&SourceFormat>,links:[u64;2],
        )->io::Result<bool> {
            if self.source_format(source)?.as_ref()!=format{return Err(denied("game audio source format changed"));}
            let checked=self.check_links(source,dest,source.layout.channels())?;
            if checked.serials!=links{return Err(denied("game audio route generation changed"));}
            self.check_receiver_format(dest)?;
            Ok(checked.all_active)
        }

        pub(super) fn check_active_format(
            &self, source: Ports, dest: Ports, format: Option<&SourceFormat>, links: [u64; 2],
        ) -> io::Result<()> {
            if self.check_pinned_format_state(source,dest,format,links)? {Ok(())}
            else {Err(io::Error::new(io::ErrorKind::WouldBlock,"isolated game audio links are paused"))}
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaybackRouteFault {
    Unverified,
    IdentityChanged,
    OutputChanged,
    Muted,
    MuteUnverified,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
impl PlaybackRouteFault {
    fn reason(self) -> &'static str {
        match self {
            Self::Unverified => "current game does not have one verified Pulse playback stream",
            Self::IdentityChanged => "game playback identity is ambiguous or changed",
            Self::OutputChanged => "game playback changed audio output",
            Self::Muted => "game playback is muted",
            Self::MuteUnverified => "game playback mute could not be verified",
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
fn assess_pulse_route(
    streams: &[crate::bigpicture::system::audio_mixer::AppAudioStream],
    app_id: u32,
    pid: u32,
    pinned: Option<crate::bigpicture::system::audio_mixer::GamePlaybackHint>,
) -> Result<crate::bigpicture::system::audio_mixer::GamePlaybackHint, PlaybackRouteFault> {
    use crate::bigpicture::system::audio_mixer::unique_game_playback_hint;

    let hint = unique_game_playback_hint(streams, app_id).ok_or(PlaybackRouteFault::Unverified)?;
    let mut matching = streams
        .iter()
        .filter(|stream| stream.stream_id.parse::<u32>().ok() == Some(hint.stream));
    let stream = matching.next().ok_or(PlaybackRouteFault::Unverified)?;
    let receipt = stream.pulse_receipt.ok_or(PlaybackRouteFault::Unverified)?;
    // The PipeWire server-stamped owner is authoritative. Pulse properties
    // may omit the security PID, but cannot contradict it or alias this node.
    if matching.next().is_some()
        || receipt.serial != hint.serial
        || stream.secure_pid.is_some_and(|seen| seen != pid)
        || receipt.secure_pid.is_some_and(|seen| seen != pid)
        || streams
            .iter()
            .filter(|stream| stream.pulse_receipt.is_some_and(|r| r.serial == hint.serial))
            .count()
            != 1
    {
        return Err(PlaybackRouteFault::IdentityChanged);
    }
    if let Some(pinned) = pinned {
        if pinned.stream != hint.stream || pinned.serial != hint.serial {
            return Err(PlaybackRouteFault::IdentityChanged);
        }
        if pinned.sink != hint.sink {
            return Err(PlaybackRouteFault::OutputChanged);
        }
    }
    // The private receiver taps the playback node, not the sink's mixed
    // output. A missing mute observation must never be read as unmuted.
    match stream.observed_pulse_mute() {
        Some(false) => Ok(hint),
        Some(true) => Err(PlaybackRouteFault::Muted),
        None => Err(PlaybackRouteFault::MuteUnverified),
    }
}

#[cfg(test)]
fn exact_pulse_hint(
    streams: &[crate::bigpicture::system::audio_mixer::AppAudioStream],
    app_id: u32,
    pid: u32,
) -> io::Result<crate::bigpicture::system::audio_mixer::GamePlaybackHint> {
    assess_pulse_route(streams, app_id, pid, None).map_err(|fault| denied(fault.reason()))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
fn observe_pulse_route(
    grant: &Admission,
    streams: &[crate::bigpicture::system::audio_mixer::AppAudioStream],
    pinned: Option<crate::bigpicture::system::audio_mixer::GamePlaybackHint>,
    monitoring: bool,
) -> io::Result<crate::bigpicture::system::audio_mixer::GamePlaybackHint> {
    assess_pulse_route(streams, grant.key.app_id, grant.owner.pid, pinned).map_err(|fault| {
        let reason = fault.reason();
        if monitoring {
            grant.source_fence.retire_observed_source_loss(reason);
            grant.route_evidence.retire();
        }
        denied(reason)
    })
}

// Call only after a complete graph snapshot, with no clock/consent/transport
// operation inside check. A mismatched port, format, or link in that snapshot
// is a source break even when Stop raced its delivery.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
fn verify_pinned_graph_observation<T>(
    source: &PcmSourceFence,
    monitoring: bool,
    check: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    check().inspect_err(|error| {
        if monitoring && error.kind() == io::ErrorKind::NotFound {
            // The private links may already be disappearing on ordinary
            // shutdown. Still fail closed while live; do not turn this
            // absence alone into affirmative replacement evidence.
            source.retire(true);
        } else if monitoring {
            source.retire_observed_source_loss("game audio route generation changed");
        }
    })
}

// A completed process result (including a failed exit) is evidence to
// inspect; a pending poll is the only operation canceled by the live fence.
// An elapsed deadline remains a timeout even if Stop also arrived.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
fn poll_route_probe<T>(
    grant: &Admission, now: Instant, deadline: Instant, completed: io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let completed = completed?;
    if now >= deadline {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "game audio graph probe timed out"));
    }
    if completed.is_none() {
        grant.require_live_probe()?;
    }
    Ok(completed)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
mod linux {
    use super::graph::{Graph, MAX_DUMP, Ports, SourceFormat};
    use super::*;
    use crate::bigpicture::system::audio_mixer::{GamePlaybackHint, parse_pactl_list_sink_inputs};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::thread;
    use std::time::Duration;

    const IO_TICK: Duration = Duration::from_millis(5);
    const COMMAND_LIMIT: Duration = Duration::from_millis(800);
    const READY_LIMIT: Duration = Duration::from_millis(1600);
    const VERIFY_INTERVAL: Duration = Duration::from_millis(180);
    static NEXT_RECEIVER: AtomicU64 = AtomicU64::new(1);

    #[derive(Default)]
    pub(super) struct CaptureBuffer {
        pipe: Option<ChildStdout>,
        chunks: PcmChunks,
        paused_partial:usize,
    }

    impl CaptureBuffer {
        pub(super) fn purge(&mut self) {
            self.chunks.clear();
            self.paused_partial=0;
            self.pipe.take();
        }

        fn fence_pending(&mut self) {
            // Preserve only byte framing, not any pre-pause PCM.
            self.paused_partial=(self.paused_partial+self.chunks.0.len())%self.chunks.1.frame_bytes();
            self.chunks.clear();
        }

        // Drain the original private pipe to empty only after all the same
        // identities are freshly re-proved active. Count already buffered
        // partial bytes in the alignment witness; never re-label those bytes.
        fn drain_setup(&mut self,until:Instant,gate:Option<&ManualPcmFence>)->io::Result<()> {
            if Instant::now() >= until { return Err(io::ErrorKind::TimedOut.into()); }
            let frame_bytes=self.chunks.1.frame_bytes();
            let mut clear_setup = || {
                let discarded = self.paused_partial + self.chunks.0.len();
                self.paused_partial = 0;
                self.chunks.clear();
                Ok(discarded)
            };
            // If Stop already won, do not discard even the in-memory prefix.
            // This gate never spans a process probe, read loop, or join.
            let mut discarded = match gate {
                Some(gate) => gate.read_live(clear_setup),
                None => clear_setup(),
            }?;
            let pipe=self.pipe.as_mut().ok_or_else(||denied("receiver closed during setup"))?;
            let mut discard=[0u8;CHUNK_BYTES];
            loop {
                if Instant::now()>=until{return Err(io::ErrorKind::TimedOut.into());}
                if let Some(gate) = gate && !gate.live() { return Err(gate.closed_read_error()); }
                let mut read=||pipe.read(&mut discard);
                let result=if let Some(gate)=gate{gate.read_live(read)}else{read()};
                match result {
                    Ok(0)=>return Err(denied("receiver exited during setup")),
                    Ok(n)=>{
                        discard[..n].fill(0);
                        discarded=discarded.checked_add(n).ok_or_else(||invalid("receiver setup backlog exceeded limit"))?;
                        if discarded>512*1024{return Err(invalid("receiver setup backlog exceeded limit"));}
                    }
                    Err(e) if e.kind()==io::ErrorKind::Interrupted && gate.is_none_or(|g| g.live()) => continue,
                    Err(e) if e.kind()==io::ErrorKind::WouldBlock=>break,
                    Err(e)=>return Err(e),
                }
            }
            if discarded%frame_bytes!=0{return Err(invalid("receiver setup had unaligned PCM"));}
            Ok(())
        }

        fn read_step(&mut self) -> io::Result<PcmRead> {
            let Some(pipe) = self.pipe.as_mut() else {
                return Err(denied("isolated receiver closed"));
            };
            self.chunks.read_from(pipe)
        }

        fn take_stop_tail(&mut self) -> Option<Vec<u8>> {
            self.paused_partial = 0;
            self.pipe.take();
            self.chunks.take_stop_tail()
        }
    }

    struct ChildGuard(Option<Child>);

    impl ChildGuard {
        fn new(child: Child) -> Self {
            Self(Some(child))
        }

        fn child(&mut self) -> &mut Child {
            self.0.as_mut().expect("owned command child")
        }

        fn into_inner(mut self) -> Child {
            self.0.take().expect("owned receiver child")
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(child) = self.0.as_mut()
                && !matches!(child.try_wait(), Ok(Some(_)))
            {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn command(program: &str, uid: u32) -> Command {
        let runtime = format!("/run/user/{uid}");
        let mut cmd = Command::new(program);
        // Only the current user's local PipeWire/Pulse daemon. Do not honor an
        // inherited remote Pulse server. Commands never run via a shell.
        cmd.env("XDG_RUNTIME_DIR", &runtime)
            .env("PIPEWIRE_RUNTIME_DIR", &runtime)
            .env_remove("PIPEWIRE_REMOTE")
            .env("PULSE_SERVER", format!("unix:{runtime}/pulse/native"))
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    fn verify_owner(grant: &Admission) -> io::Result<()> {
        verify_owner_if(grant, || grant.require_live_probe())
    }
    fn verify_owner_if(grant: &Admission, authorize: impl Fn() -> io::Result<()>) -> io::Result<()> {
        authorize()?;
        grant.owner.verify_live().inspect_err(|_| grant.source_fence.retire(true))?;
        authorize()
    }

    fn authorized(grant: &Admission) -> io::Result<()> {
        verify_owner(grant)?;
        current_mono_ns(grant)?;
        Ok(())
    }

    fn current_mono_ns(grant: &Admission) -> io::Result<u64> {
        let (observed, now) = wake_observation()?;
        if !grant.wake_fence.accepts(observed) {
            return Err(denied("game audio crossed suspend or wake generation"));
        }
        Ok(now)
    }

    fn tool_output(
        grant: &Admission,
        program: &'static str,
        args: &[&str],
        uid: u32,
        limit: usize,
    ) -> io::Result<Vec<u8>> {
        grant.require_live_probe()?;
        let mut child = ChildGuard::new(
            command(program, uid)
                .args(args)
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let stdout = child
            .child()
            .stdout
            .take()
            .ok_or_else(|| invalid("isolated tool pipe unavailable"))?;
        let reader = thread::Builder::new()
            .name("recording-game-audio-probe".into())
            .spawn(move || {
                let mut bytes = Vec::new();
                stdout
                    .take(limit as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map(|_| bytes)
            })?;
        let until = Instant::now() + COMMAND_LIMIT;
        let status = loop {
            let completed = child.child().try_wait();
            match poll_route_probe(grant, Instant::now(), until, completed) {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => thread::sleep(IO_TICK),
                Err(error) => break Err(error),
            }
        };
        // The helper has no descendants or inherited writer. Killing it
        // wakes the bounded read even when the PipeWire service stalled.
        drop(child);
        let bytes = reader
            .join()
            .map_err(|_| invalid("isolated probe reader failed"))??;
        if bytes.len() > limit || !status?.success() {
            return Err(invalid("local audio graph tool failed"));
        }
        Ok(bytes)
    }

    fn graph(grant: &Admission, uid: u32) -> io::Result<Graph> {
        Graph::parse(&tool_output(grant, "pw-dump", &[], uid, MAX_DUMP)?)
    }

    fn pulse(
        grant: &Admission,
        uid: u32,
        pinned: Option<GamePlaybackHint>,
        monitoring: bool,
    ) -> io::Result<GamePlaybackHint> {
        // Failure/cancellation of the command is not a playback observation.
        let raw = tool_output(grant, "pactl", &["list", "sink-inputs"], uid, MAX_DUMP)?;
        let text =
            std::str::from_utf8(&raw).map_err(|_| invalid("invalid local Pulse snapshot"))?;
        observe_pulse_route(grant, &parse_pactl_list_sink_inputs(text), pinned, monitoring)
    }

    struct Route {
        uid: u32,
        pid: u32,
        name: String,
        pulse: GamePlaybackHint,
        source: Ports,
        source_format: Option<SourceFormat>,
        dest: Ports,
        links: [u64; 2],
    }

    struct RouteObservation {
        proof:evidence::Sample,
        active:bool,
    }

    impl Route {
        fn check(&mut self, grant: &Admission, monitoring: bool) -> io::Result<RouteObservation> {
            let active=std::cell::Cell::new(false);
            let proof=evidence::sample_route(
                || current_mono_ns(grant),
                || {
                    authorized(grant)?;
                    pulse(grant, self.uid, Some(self.pulse), monitoring)?;
                    Ok(())
                },
                || {
                    let g = graph(grant, self.uid)?;
                    verify_pinned_graph_observation(&grant.source_fence, monitoring, || {
                        if g.playback(grant.owner.pid, self.uid, self.pulse.serial)? != self.source {
                            return Err(denied("game audio route generation changed"));
                        }
                        Ok(())
                    })?;
                    // An expected private receiver teardown is not positive
                    // evidence against the game route. Still reject this probe.
                    let receiver = g.receiver(self.pid, self.uid, &self.name)?;
                    verify_pinned_graph_observation(&grant.source_fence, monitoring, || {
                        if receiver != self.dest {
                            return Err(denied("isolated receiver identity changed"));
                        }
                        Ok(())
                    })?;
                    if !monitoring {
                        g.pin_setup_format(self.source, &mut self.source_format)?;
                    }
                    active.set(verify_pinned_graph_observation(&grant.source_fence, monitoring, ||
                        g.check_pinned_format_state(self.source, self.dest, self.source_format.as_ref(), self.links))?);
                    if monitoring && !active.get() {
                        // Fence a proved link pause before returning this
                        // observation. If Stop won the race and the old
                        // episode cannot be paused, it cannot drain either.
                        let now = current_mono_ns(grant)?;
                        pause_episode(grant, now, false, None).inspect_err(|_| {
                            grant.source_fence.retire_observed_source_loss("isolated game audio links are paused");
                        })?;
                    }
                    authorized(grant)
                },
            )?;
            Ok(RouteObservation{proof,active:active.get()})
        }
    }

    fn setup(
        grant: &Arc<Admission>,
        until: Instant,
        uid: u32,
        source: Ports,
        mut source_format: Option<SourceFormat>,
        hint: GamePlaybackHint,
        pid: u32,
        name: String,
    ) -> io::Result<(Route, evidence::Sample)> {
        let dest = loop {
            authorized(grant)?;
            let g = graph(grant, uid)?;
            g.pin_setup_format(source, &mut source_format)?;
            if g.playback(grant.owner.pid, uid, hint.serial)? != source {
                return Err(denied("game source changed before linking"));
            }
            match g.receiver(pid, uid, &name) {
                Ok(dest) => {
                    g.check_links(source, dest, 0)?;
                    break dest;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && Instant::now() < until => {
                    thread::sleep(IO_TICK);
                }
                Err(e) => return Err(e),
            }
        };
        // Only the private receiver is changed. No system mix, default sink
        // monitor, microphone, daemon config change or auto route.
        for index in 0..source.layout.channels() {
            authorized(grant)?;
            pulse(grant, uid, Some(hint), false)?;
            // Check the exact port generations as close as possible to linking.
            // Do not resolve a new endpoint if this pinned route changed.
            let g = graph(grant, uid)?;
            g.pin_setup_format(source, &mut source_format)?;
            if g.playback(grant.owner.pid, uid, hint.serial)? != source
                || g.receiver(pid, uid, &name)? != dest
            {
                return Err(denied("game audio ports changed before linking"));
            }
            g.check_links(source, dest, index)?;
            authorized(grant)?;
            let from = source.ids[index].to_string();
            let to = dest.ids[index].to_string();
            tool_output(grant, "pw-link", &["--linger", &from, &to], uid, 4096)?;
        }
        let g = graph(grant, uid)?;
        g.pin_setup_format(source, &mut source_format)?;
        if g.playback(grant.owner.pid, uid, hint.serial)? != source
            || g.receiver(pid, uid, &name)? != dest
        {
            return Err(denied("game audio ports changed during linking"));
        }
        let links = g.check_links(source, dest, source.layout.channels())?.serials;
        let mut route = Route {
            uid,
            pid,
            name,
            pulse: hint,
            source,
            source_format,
            dest,
            links,
        };
        // Link installation can precede PipeWire activation. Wait only before
        // the first proof, and only on the pinned route. The live monitor
        // treats a later pause as terminal instead of reusing buffered PCM.
        loop {
            match route.check(grant, false) {
                Ok(observed) if observed.active=>return Ok((route,observed.proof)),
                Err(error) if error.kind()!=io::ErrorKind::WouldBlock=>return Err(error),
                _=>{
                    let remaining=until.saturating_duration_since(Instant::now());
                    if remaining<=VERIFY_INTERVAL{return Err(io::ErrorKind::TimedOut.into());}
                    thread::sleep(VERIFY_INTERVAL);
                    if Instant::now()>=until{return Err(io::ErrorKind::TimedOut.into());}
                }
            }
        }
    }

    // Only an existing live consent can continue waiting: an active fresh
    // episode may race a reader's prior sample, or a truly bounded pause.
    pub(super) fn pause_current(grant:&Admission)->io::Result<()> {
        authorized(grant)?;
        let now=current_mono_ns(grant)?;
        match grant.source_fence.active_stamp()? {
            Some(_) if evidence::fresh(grant.route_evidence.load(),now)=>Ok(()),
            None if grant.source_fence.pause_within_limit(now)=>Ok(()),
            _=>Err(invalid("game audio rejoin expired")),
        }
    }

    fn pause_episode(grant:&Admission,now:u64,proved:bool,expected:Option<u64>)->io::Result<bool> {
        grant.source_fence.pause(now,proved,expected,||{
            if !grant.route_evidence.suspend(now){return false;}
            if let Ok(mut pcm)=grant.pcm.lock(){pcm.fence_pending();true}else{false}
        })
    }

    fn monitor_observation(grant:&Admission,observed:RouteObservation)->io::Result<()> {
        authorized(grant)?;
        if !observed.active {
            let now=current_mono_ns(grant)?;
            pause_episode(grant,now,true,None)?;
            return Ok(());
        }
        // Exact current route proof is committed to the matching PCM
        // episode, never reassigned to whatever happens to be current later.
        evidence::monitor_active(grant, observed.proof, || current_mono_ns(grant), || {
            grant.pcm.lock().map_err(|_| denied("receiver buffer unavailable"))?
                .drain_setup(Instant::now()+Duration::from_millis(100),grant.manual_pcm.as_deref())
        }, || authorized(grant))
    }

    fn verify_receiver_owner(grant: &Admission) -> io::Result<()> {
        verify_receiver_owner_if(grant,||grant.current(grant.epoch))
    }
    fn verify_receiver_owner_if(grant:&Admission,current:impl Fn()->bool)->io::Result<()>{
        verify_owner_if(grant, || if current() { Ok(()) } else { Err(grant.error()) })?;
        let mut slot = grant
            .child
            .lock()
            .map_err(|_| io::Error::other("isolated receiver slot unavailable"))?;
        let ended = match slot.as_mut() {
            Some(child) => child.try_wait().inspect_err(|_| grant.source_fence.retire(true))?.is_some(),
            None => true,
        };
        if ended {
            grant.source_fence.retire(true);
            // A closed producer can leave previously buffered PCM.
            // Never obtain or forward it after producer loss.
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "isolated game audio receiver disappeared",
            ));
        }
        Ok(())
    }

    pub(super) fn delivery_time(grant: &Admission) -> io::Result<u64> {
        delivery::verify(grant, || verify_receiver_owner(grant), || current_mono_ns(grant))
    }

    fn buffered_delivery_time(grant: &Admission) -> io::Result<u64> {
        delivery::verify_buffered(
            grant,
            || verify_receiver_owner_if(grant, || grant.current(grant.epoch) || grant.stop_tail_current()),
            || current_mono_ns(grant),
        )
    }

    pub(super) struct Backend {
        clock: SampleClock,
        clock_generation:u64,
        monitor: Option<thread::JoinHandle<()>>,
    }

    impl Backend {
        pub(super) fn open(grant: Arc<Admission>) -> io::Result<Self> {
            authorized(&grant)?;
            let uid = unsafe { libc::geteuid() };
            let hint = pulse(&grant, uid, None, false)?;
            let snapshot = graph(&grant, uid)?;
            let source = snapshot.playback(grant.owner.pid, uid, hint.serial)?;
            let source_format = snapshot.source_format(source)?;
            let name = format!(
                "aurora-game-replay-{}-{}-{}",
                std::process::id(),
                mono_ns()?,
                NEXT_RECEIVER.fetch_add(1, Ordering::Relaxed)
            );
            let properties = format!(
                "--properties={{ node.name = {name} node.autoconnect = false node.dont-fallback = true node.dont-reconnect = true node.dont-move = true stream.capture.sink = false }}"
            );
            let rate = format!("--rate={SAMPLE_RATE}");
            let pid;
            {
                let mut child_slot = grant
                    .child
                    .lock()
                    .map_err(|_| denied("receiver slot unavailable"))?;
                if grant.stopped.load(Ordering::Acquire) {
                    return Err(grant.error());
                }
                let mut cmd = command("pw-cat", uid);
                cmd.args(["--record", "--target=0", &rate])
                    .args(source.layout.channel_args())
                    .args(["--format=s16", "--latency=20ms", "--media-role=Game", &properties]);
                if source.layout == InputLayout::Mono {
                    // Same direct pw-cat raw mono interface used by native
                    // audio; layout/format are still checked on the graph.
                    cmd.arg("--raw");
                }
                let mut private = ChildGuard::new(cmd.arg("-").stdout(Stdio::piped()).spawn()?);
                pid = private.child().id();
                let pipe = private
                    .child()
                    .stdout
                    .take()
                    .ok_or_else(|| invalid("private PCM pipe unavailable"))?;
                let fd = pipe.as_raw_fd();
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                if flags < 0
                    || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
                {
                    return Err(io::Error::last_os_error());
                }
                let mut pcm = grant
                    .pcm
                    .lock()
                    .map_err(|_| denied("receiver buffer unavailable"))?;
                if grant.stopped.load(Ordering::Acquire) {
                    return Err(grant.error());
                }
                // Bind the byte framing once to this admission's proven
                // source layout. No receiver or buffered data is reused.
                if pcm.pipe.is_some() || !pcm.chunks.0.is_empty() {
                    return Err(denied("private PCM buffer already belongs to another stream"));
                }
                pcm.chunks = PcmChunks::for_layout(source.layout);
                pcm.pipe = Some(pipe);
                // Transfer the child to the shared synchronous revoke gate.
                *child_slot = Some(private.into_inner());
            }
            let (mut route, sample) = setup(
                &grant,
                Instant::now() + READY_LIMIT,
                uid,
                source,
                source_format,
                hint,
                pid,
                name,
            )?;
            // Discard the setup interval, including a possible half-connected
            // input frame. Never publish bytes captured before link proof.
            {
                let mut pcm = grant
                    .pcm
                    .lock()
                    .map_err(|_| denied("receiver buffer unavailable"))?;
                pcm.drain_setup(Instant::now()+Duration::from_millis(100),grant.manual_pcm.as_deref())?;
            }
            // Anchor immediately after the verified setup drain. A delayed
            // first read must not re-label pre-encoder buffered bytes as live.
            let clock = SampleClock::after_drain(grant.epoch, current_mono_ns(&grant)?)?;
            authorized(&grant)?;
            // The PCM drain is part of the first proof's age, not a
            // reason to timestamp that proof again.
            evidence::publish(&grant, sample, || current_mono_ns(&grant))?;
            let monitor_grant = grant.clone();
            let monitor = thread::Builder::new()
                .name("recording-game-audio-watch".into())
                .spawn(move || {
                    while monitor_grant.current(monitor_grant.epoch) {
                        thread::park_timeout(VERIFY_INTERVAL);
                        if !monitor_grant.current(monitor_grant.epoch) {
                            break;
                        }
                        if let Err(error) = route.check(&monitor_grant, true)
                            .and_then(|observed| monitor_observation(&monitor_grant, observed))
                        {
                            monitor_grant.handle_monitor_error(&error);
                            return;
                        }
                    }
                    // An explicit stop owns only pre-fence buffered bytes and
                    // old route evidence. Do not probe/publish new proof, and
                    // do not purge them merely because live reads were fenced.
                    if !monitor_grant.monitor_tail_current() {
                        monitor_grant.stop("game audio no longer authorized");
                    }
                })?;
            Ok(Self { clock, clock_generation:0, monitor: Some(monitor) })
        }

        pub(super) fn join_monitor(&mut self) {
            if let Some(monitor) = self.monitor.take() {
                // Wake idle observation promptly; in-flight probes cancel on
                // the retired grant and reap their own child and pipe reader.
                monitor.thread().unpark();
                let _ = monitor.join();
            }
        }

        pub(super) fn next(
            &mut self,
            grant: &Admission,
            deadline: Instant,
            rejoin: Option<ProvedRejoinBlock>,
        ) -> io::Result<Option<TimestampedPcm>> {
            loop {
                if Instant::now()>=deadline{return Ok(None);}
                let Some((generation,anchor))=grant.source_fence.active_stamp()? else {
                    pause_current(grant)?;
                    thread::sleep(deadline.saturating_duration_since(Instant::now()).min(IO_TICK));
                    continue;
                };
                if self.clock_generation!=generation {
                    // The prior SampleClock remains retired. Only the actual
                    // verified post-drain timestamp seeds this new instance.
                    self.clock=SampleClock::after_drain(grant.epoch,anchor)?;
                    self.clock_generation=generation;
                }
                let before_read=delivery_time(grant)?;
                let step=grant.source_fence.observe_generation(Some(generation),||{
                    if grant.stopped.load(Ordering::Acquire)||grant.route_evidence.is_retired(){return Err(io::ErrorKind::Interrupted.into());}
                    self.clock.read_live_step(grant.epoch,generation,before_read,rejoin,||{
                        let read=||grant.pcm.lock().map_err(|_|denied("receiver buffer unavailable"))?.read_step();
                        if let Some(gate)=&grant.manual_pcm{gate.read_live(read)}else{read()}
                    })
                })?;
                match step {
                    PcmRead::Packet(mut pcm) => {
                        let now=delivery::validate_pcm(&mut pcm,||buffered_delivery_time(grant))?;
                        return grant.source_fence.observe_generation(Some(generation),||{
                            self.clock.finish_live_read(grant.epoch, generation, now, rejoin, &mut pcm)
                        }).inspect_err(|_|pcm.fill(0)).map(Some);
                    }
                    PcmRead::Stalled=>{
                        if pause_episode(grant,before_read,false,Some(generation))? {
                            if let Some(monitor)=self.monitor.as_ref(){monitor.thread().unpark();}
                        }
                    }
                    // Positive progress can be followed by another ready
                    // fragment. Only idle/interrupted attempts back off.
                    PcmRead::Partial => continue,
                    PcmRead::Empty(_) | PcmRead::Interrupted => {}
                }
                thread::sleep(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(IO_TICK),
                );
            }
        }

        pub(super) fn finish_stop_tail(
            &mut self,
            grant: &Admission,
        ) -> io::Result<Option<TimestampedPcm>> {
            delivery::finish_stop_tail(
                grant,
                self.clock_generation,
                &mut self.clock,
                || verify_receiver_owner_if(grant,||grant.current(grant.epoch)||grant.stop_tail_current()),
                || current_mono_ns(grant),
                |admit| {
                    let mut pcm = grant
                        .pcm
                        .lock()
                        .map_err(|_| invalid("receiver buffer unavailable"))?;
                    if admit {
                        Ok(pcm.take_stop_tail())
                    } else {
                        pcm.purge();
                        Ok(None)
                    }
                },
            )
        }
    }

    #[test]
    fn w34_recording_audio_changed_route_stops_and_purges_pending_pcm() {
        struct Scope;

        impl RecordingAudioScope for Scope {
            fn recording_audio_key(&self) -> (u64, u32, u64, &str) {
                (1, 7, 8, "test-output")
            }
        }

        let owner = GamePlaybackOwner::new(42, 678, "/synthetic/game".to_owned()).unwrap();
        let receipt = RecordingAudioReceipt::confirm(&Scope, 2, owner, true, Arc::new(|| true))
            .unwrap();
        let grant = &receipt.0;
        let start = 5_000_000_000;
        let clock = || Ok(start);
        let sample = evidence::sample_route(clock, || Ok(()), || Ok(())).unwrap();
        evidence::publish(grant, sample, clock).unwrap();
        // No receiver, PCM device, or real data: seed only an in-memory block.
        grant.pcm.lock().unwrap().chunks.0 = vec![0x55; FRAME_BYTES * 2];
        assert!(!evidence::refresh(
            grant,
            || Err(denied("game audio route generation changed")),
            || Ok(start + 1),
        ));
        assert!(!grant.current(2));
        assert!(grant.pcm.lock().unwrap().chunks.0.is_empty());
        assert!(!evidence::fresh(grant.route_evidence.load(), start + 1));
        let late = evidence::sample_route(|| Ok(start + 2), || Ok(()), || Ok(())).unwrap();
        assert!(evidence::publish(grant, late, || Ok(start + 3)).is_err());
        assert!(grant.pcm.lock().unwrap().chunks.0.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[derive(Clone, Copy)]
    struct Scope(u64, u32, u64, &'static str);
    impl RecordingAudioScope for Scope {
        fn recording_audio_key(&self) -> (u64, u32, u64, &str) {
            (self.0, self.1, self.2, self.3)
        }
    }

    fn owner() -> GamePlaybackOwner {
        GamePlaybackOwner::new(42, 678, "/user.slice/synthetic-game.scope".to_string()).unwrap()
    }

    #[test]
    fn w34_recording_audio_times_the_whole_probe_from_its_earliest_sample() {
        use std::cell::Cell;

        let start = 5_000_000_000;
        for (pulse_ms, total_ms, expected) in [
            (200, 649, true),
            (200, 650, true),
            (200, 651, false),
            (200, 700, false),
            (700, 700, false),
        ] {
            let now = Cell::new(start);
            let graph_reads = Cell::new(0);
            let sample = evidence::sample_route(
                || Ok(now.get()),
                || {
                    now.set(start + pulse_ms * 1_000_000);
                    Ok(())
                },
                || {
                    graph_reads.set(graph_reads.get() + 1);
                    now.set(start + total_ms * 1_000_000);
                    Ok(())
                },
            );
            assert_eq!(sample.is_ok(), expected, "probe total: {total_ms} ms");
            assert_eq!(graph_reads.get(), if pulse_ms <= 650 { 1 } else { 0 });
            if let Ok(sample) = sample {
                let receipt = RecordingAudioReceipt::confirm(
                    &Scope(1, 7, 8, "test-output"),
                    2,
                    owner(),
                    true,
                    Arc::new(|| true),
                )
                .unwrap();
                evidence::publish(&receipt.0, sample, || Ok(now.get())).unwrap();
                assert_eq!(receipt.0.route_evidence.load(), start);
            }
        }
    }

    #[test]
    fn w34_recording_audio_rejects_expired_setup_and_late_refresh_after_clear() {
        let start = 5_000_000_000;
        let receipt = RecordingAudioReceipt::confirm(
            &Scope(1, 7, 8, "test-output"),
            2,
            owner(),
            true,
            Arc::new(|| true),
        )
        .unwrap();
        let sample = || evidence::sample_route(|| Ok(start), || Ok(()), || Ok(())).unwrap();
        // The completed setup check was sound, but its proof aged during drain.
        assert!(evidence::publish(&receipt.0, sample(), || Ok(start + 651_000_000)).is_err());
        assert_eq!(receipt.0.route_evidence.load(), 0);
        evidence::publish(&receipt.0, sample(), || Ok(start + 649_000_000)).unwrap();
        let renewal = start + 100_000_000;
        let sample_at = |t| evidence::sample_route(|| Ok(t), || Ok(()), || Ok(()));
        assert!(evidence::refresh(
            &receipt.0,
            || sample_at(renewal),
            || Ok(start + 650_000_000),
        ));
        assert_eq!(receipt.0.route_evidence.load(), renewal);
        // A new round can itself still be fresh when the previous proof has
        // already expired; it must not make that unverified gap feedable.
        let late = renewal + 651_000_000;
        assert!(!evidence::refresh(
            &receipt.0,
            || sample_at(renewal + 200_000_000),
            || Ok(late),
        ));
        assert!(!receipt.0.current(2));
        assert!(!evidence::fresh(receipt.0.route_evidence.load(), late));
    }

    #[test]
    fn w34_recording_audio_revoke_during_publish_is_terminal() {
        let start = 5_000_000_000;
        let receipt = RecordingAudioReceipt::confirm(
            &Scope(1, 7, 8, "test-output"),
            2,
            owner(),
            true,
            Arc::new(|| true),
        )
        .unwrap();
        let sample = evidence::sample_route(|| Ok(start), || Ok(()), || Ok(())).unwrap();
        // Revoke after the publication gate observed the grant as current.
        assert!(
            evidence::publish(&receipt.0, sample, || {
                receipt.revoke();
                Ok(start + 1)
            })
            .is_err()
        );
        assert!(!evidence::fresh(receipt.0.route_evidence.load(), start + 1));
        assert!(!receipt.0.current(2));
        assert!(!evidence::fresh(0, 1));
        assert!(!evidence::fresh(start, start - 1));
    }

    #[test]
    fn w13_recording_audio_rechecks_actual_live_pid_and_cgroup() {
        let fields = vec!["1"; 18].join(" ");
        let stat = |state, start| format!("42 (synthetic ) name) {state} {fields} {start}");
        assert_eq!(live_process_birth(&stat("S", 678), 42), Some(678));
        assert!(live_process_birth(&stat("S", 678), 41).is_none());
        assert!(live_process_birth(&stat("Z", 678), 42).is_none());
        assert!(live_process_birth(&stat("S", 0), 42).is_none());
        for invalid in ["/", "//user.slice", "/../user.slice", "/slice/.", "/slice//nested", "/slice/"] {
            assert!(GamePlaybackOwner::new(42, 678, invalid.into()).is_err());
        }
        assert!(GamePlaybackOwner::new(42, 678, "/slice/game.scope/nested".into()).is_ok());
    }

    #[test]
    fn w37_recording_audio_delivery_rejects_reused_pid_scope_and_missing_owner() {
        use std::cell::Cell;

        const START: u64 = 5_000_000_000;
        let scope = Scope(1, 7, 8, "test-output");
        for fault in ["reuse", "switch", "missing", "cgroup", "receiver", "expired", "retired"] {
            let scope_live = Arc::new(AtomicBool::new(true));
            let observed = scope_live.clone();
            let receipt = RecordingAudioReceipt::confirm(
                &scope,
                2,
                owner(),
                true,
                Arc::new(move || observed.load(Ordering::Acquire)),
            )
            .unwrap();
            let grant = &receipt.0;
            let sample = evidence::sample_route(|| Ok(START), || Ok(()), || Ok(())).unwrap();
            evidence::publish(grant, sample, || Ok(START)).unwrap();
            let birth = Cell::new(Some(678));
            let cgroup = Cell::new("/user.slice/synthetic-game.scope");
            let verify_owner = || {
                grant.owner.verify_observed(
                    || birth.get(),
                    || Ok(format!("0::{}", cgroup.get())),
                )
            };
            let mut synthetic_pcm = vec![0x37; CHUNK_BYTES];
            let accepted = delivery::validate_pcm(&mut synthetic_pcm, || {
                delivery::verify(grant, verify_owner, || Ok(START + 20_000_000))
            });
            assert_eq!(accepted.unwrap(), START + 20_000_000);
            assert!(synthetic_pcm.iter().all(|byte| *byte == 0x37));

            let rejected = delivery::validate_pcm(&mut synthetic_pcm, || {
                delivery::verify(
                    grant,
                    || {
                        match fault {
                            "reuse" => birth.set(Some(679)), // same PID, different birth
                            "switch" => scope_live.store(false, Ordering::Release),
                            "missing" => birth.set(None),
                            "cgroup" => cgroup.set("/user.slice/other-game.scope"),
                            "receiver" => return Err(io::ErrorKind::BrokenPipe.into()),
                            _ => {}
                        }
                        verify_owner()
                    },
                    || match fault {
                        "expired" => Ok(START + 651_000_000),
                        "retired" => {
                            receipt.revoke(); // between route read and final handoff
                            Ok(START + 30_000_000)
                        }
                        _ => Ok(START + 30_000_000),
                    },
                )
            });
            let error = rejected.expect_err(fault);
            assert!(synthetic_pcm.iter().all(|byte| *byte == 0), "{fault}");
            grant.stop(delivery::stop_reason(&error));
            scope_live.store(true, Ordering::Release);
            birth.set(Some(678));
            assert!(!grant.current(2), "{fault} resumed the retired receipt");
        }
    }

    #[test]
    fn w37_recording_audio_requires_the_same_process_on_both_sides_of_cgroup_read() {
        use std::cell::Cell;

        let owner = owner();
        let birth = Cell::new(Some(678));
        let good_group = || Ok("0::/user.slice/synthetic-game.scope".to_owned());
        assert!(owner.verify_observed(|| birth.get(), good_group).is_ok());
        for after in [None, Some(679)] {
            birth.set(Some(678));
            assert!(owner.verify_observed(
                || birth.get(),
                || {
                    birth.set(after);
                    good_group()
                },
            ).is_err());
        }
    }

    #[test]
    fn w12_recording_audio_consent_is_same_scope_and_revokes_all_clones() {
        let scope = Scope(1, 7, 8, "test-output");
        assert!(
            RecordingAudioReceipt::confirm(&scope, 2, owner(), false, Arc::new(|| true)).is_err()
        );
        assert!(
            RecordingAudioReceipt::confirm(&scope, 0, owner(), true, Arc::new(|| true)).is_err()
        );
        assert!(GamePlaybackOwner::new(42, 678, "/".into()).is_err());
        let live = Arc::new(AtomicBool::new(true));
        let observed = live.clone();
        let receipt = RecordingAudioReceipt::confirm(
            &scope,
            2,
            owner(),
            true,
            Arc::new(move || observed.load(Ordering::Acquire)),
        )
        .unwrap();
        fn send<T: Clone + Send + 'static>(_: &T) {}
        send(&receipt);
        assert!(open(&Scope(9, 7, 8, "test-output"), 2, &receipt).is_err());
        assert!(open(&Scope(1, 7, 8, "other-output"), 2, &receipt).is_err());
        assert!(open(&Scope(1, 7, 9, "test-output"), 2, &receipt).is_err());
        assert!(open(&scope, 3, &receipt).is_err());
        assert!(!receipt.0.used.load(Ordering::Acquire));
        live.store(false, Ordering::Release);
        assert!(open(&scope, 2, &receipt).is_err());
        receipt.clone().revoke();
        live.store(true, Ordering::Release);
        assert!(!receipt.0.current(2));
    }

    #[test]
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64", target_endian = "little")))]
    fn w12_recording_audio_unsupported_open_does_not_fall_back_and_is_one_shot() {
        let scope = Scope(1, 7, 8, "test-output");
        let receipt =
            RecordingAudioReceipt::confirm(&scope, 2, owner(), true, Arc::new(|| true)).unwrap();
        assert_eq!(
            open(&scope, 2, &receipt).err().unwrap().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            open(&scope, 2, &receipt).err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn w12_recording_audio_pts_uses_exact_stereo_sample_count_and_rejects_backlog() {
        let mut bad=SampleClock::after_drain(2,980_000_000).unwrap();
        assert!(bad.packet(2,1_000_000_000,vec![0;CHUNK_BYTES-2]).is_err());
        assert!(bad.packet(2,1_000_000_000,vec![0;CHUNK_BYTES]).is_err());
        let mut c=SampleClock::after_drain(2,980_000_000).unwrap();
        let a = c.packet(2, 1_000_000_000, vec![0; CHUNK_BYTES]).unwrap();
        let b = c.packet(2, 1_020_000_000, vec![0; CHUNK_BYTES]).unwrap();
        assert_eq!(
            (a.epoch, a.pts_ns, a.pcm.len()),
            (2, 980_000_000, CHUNK_BYTES)
        );
        assert_eq!(b.pts_ns - a.pts_ns, 20_000_000);
        assert!(c.packet(2, 2_000_000_000, vec![0; CHUNK_BYTES]).is_err());
    }

    #[test]
    fn w40_pcm_stale_initial_read_and_epoch_change_never_reanchor() {
        let start=1_000_000_000;
        for (epoch,read) in [(7,start+61_000_000),(8,start+20_000_000),(7,start-1)] {
            let mut c=SampleClock::after_drain(7,start).unwrap();
            assert!(c.packet(epoch,read,vec![0;CHUNK_BYTES]).is_err());
            assert!(c.packet(7,start+20_000_000,vec![0;CHUNK_BYTES]).is_err());
        }
        let mut c=SampleClock::after_drain(7,start).unwrap();
        let first=c.packet(7,start+20_000_000,vec![0;CHUNK_BYTES]).unwrap();
        let next=c.packet(7,start+41_000_000,vec![0;CHUNK_BYTES]).unwrap();
        assert_eq!((first.pts_ns,next.pts_ns),(start,start+20_000_000));
        assert!(c.packet(7,start+40_000_000,vec![0;CHUNK_BYTES]).is_err());
    }

    #[test]
    fn w43_pcm_clock_preserves_exact_sample_sum_through_bounded_pull_delay() {
        let at=9_000_000_000;
        let mut c=SampleClock::after_drain(7,at).unwrap();
        let a=c.packet(7,at+20_000_000,vec![0;CHUNK_BYTES]).unwrap();
        // A userspace scheduling delay is not a new hardware timestamp. Keep
        // the real sample count, do not stretch a packet or inject samples.
        let b=c.packet(7,at+60_000_000,vec![0;CHUNK_BYTES]).unwrap();
        assert_eq!(a.end_ns(),Some(b.pts_ns));
        assert_eq!(b.end_ns(),Some(at+40_000_000));
        let expected=at+60_000_000;
        assert!(c.packet(7,expected+MAX_CLOCK_DRIFT_NS+1,vec![0;CHUNK_BYTES]).is_err());
        assert!(c.packet(7,expected,vec![0;CHUNK_BYTES]).is_err()); // no re-anchor after a jump
        let mut replaced=SampleClock::after_drain(7,at).unwrap();
        assert!(replaced.packet(7,at+20_000_000,vec![0;CHUNK_BYTES/2]).is_err());
        assert!(replaced.packet(8,at+20_000_000,vec![0;CHUNK_BYTES]).is_err());
    }

    struct PipeSignal(io::ErrorKind);

    impl io::Read for PipeSignal {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(self.0.into())
        }
    }

    #[test]
    fn w52_game_pcm_quantum_changes_keep_thirty_seconds_of_receiver_frames() {
        let at = 9_000_000_000;
        let mut clock = SampleClock::after_drain(7, at).unwrap();
        let mut chunks = PcmChunks::default();
        let mut previous_end = at;
        for block in 0..1500usize {
            // Synthetic stdout *after* fixed-rate conversion. Simulate two
            // upstream-rate periods with different, even unaligned pipe
            // fragments. This does not simulate PipeWire resampling itself.
            let cuts = if block < 750 { [17, 1783] } else { [1023, 2777] };
            let bytes: Vec<_> = (0..CHUNK_BYTES)
                .map(|i| ((i * 3 + block) % 251) as u8)
                .collect();
            let mut lead = &bytes[..cuts[0]];
            let mut middle = &bytes[cuts[0]..cuts[1]];
            let mut tail = &bytes[cuts[1]..];
            assert!(matches!(chunks.read_from(&mut lead).unwrap(), PcmRead::Partial));
            let mut interrupted = PipeSignal(io::ErrorKind::Interrupted);
            assert!(matches!(chunks.read_from(&mut interrupted).unwrap(), PcmRead::Interrupted));
            let mut idle = PipeSignal(io::ErrorKind::WouldBlock);
            let PcmRead::Empty(buffered) = chunks.read_from(&mut idle).unwrap() else {
                panic!("partial data must not be delivered");
            };
            assert_eq!(buffered, cuts[0]);
            clock.wait_for_more(7, previous_end + 10_000_000, buffered).unwrap();
            assert!(matches!(chunks.read_from(&mut middle).unwrap(), PcmRead::Partial));
            let PcmRead::Packet(pcm) = chunks.read_from(&mut tail).unwrap() else {
                panic!("full data must be delivered");
            };
            let jitter = (block % 3) as u64 * 2_000_000;
            let packet = clock.packet(7, previous_end + 20_000_000 + jitter, pcm).unwrap();
            assert_eq!(packet.pts_ns, previous_end);
            assert_eq!(packet.pcm, bytes);
            previous_end = packet.end_ns().unwrap();
        }
        assert_eq!(previous_end - at, 30_000_000_000);
    }

    #[test]
    fn w52_ring_pcm_late_partial_or_eintr_retires_clock_without_fake_idle() {
        let at=9_000_000_000;
        for first in [true,false] {
            let ready=if first {at} else {at+20_000_000};
            let bound=if first {MAX_FIRST_CLOCK_DRIFT_NS} else {MAX_CLOCK_DRIFT_NS};
            let limit=ready+20_000_000+bound;
            for kind in [0,1,2] {
                let mut clock=SampleClock::after_drain(7,at).unwrap();
                if !first {clock.packet(7,ready,vec![0;CHUNK_BYTES]).unwrap();}
                assert!(matches!(clock.observe_read(7,limit,||Ok(PcmRead::Partial)).unwrap(),PcmRead::Partial));
                let err=clock.observe_read(7,limit+1,||Ok(match kind {
                    0=>PcmRead::Partial,1=>PcmRead::Interrupted,_=>PcmRead::Packet(vec![0;CHUNK_BYTES]),
                })).err().unwrap();
                assert_eq!(err.kind(),io::ErrorKind::InvalidData);
                assert!(clock.retired);
                assert!(clock.observe_read(7,limit+2,||panic!("retired clock read")).is_err());
                assert!(clock.packet(7,limit,vec![0;CHUNK_BYTES]).is_err());
            }
            let mut idle=SampleClock::after_drain(7,at).unwrap();
            if !first {idle.packet(7,ready,vec![0;CHUNK_BYTES]).unwrap();}
            assert_eq!(idle.observe_read(7,limit+1,||Ok(PcmRead::Empty(0))).err().unwrap().kind(),io::ErrorKind::TimedOut);
        }
    }
    #[test]
    fn w52_game_pcm_empty_pipe_breaks_late_first_and_resumed_partial() {
        let at = 9_000_000_000;
        for (first, expected, bound) in [
            (true, at, MAX_FIRST_CLOCK_DRIFT_NS),
            (false, at + 20_000_000, MAX_CLOCK_DRIFT_NS),
        ] {
            let mut clock = SampleClock::after_drain(7, at).unwrap();
            if !first {
                clock.packet(7, expected, vec![0x42; CHUNK_BYTES]).unwrap();
            }
            let late = expected + pcm_frames_ns(1).unwrap() + bound + 1;
            // Seven bytes means one entire frame, never two. The old path
            // would not observe this gap and could timestamp resumed bytes
            // using the expected (long past) start of this same block.
            let mut chunks = PcmChunks::default();
            let mut head = &[0x73; 7][..];
            assert!(matches!(chunks.read_from(&mut head).unwrap(), PcmRead::Partial));
            let mut idle = PipeSignal(io::ErrorKind::WouldBlock);
            let PcmRead::Empty(buffered) = chunks.read_from(&mut idle).unwrap() else {
                panic!("incomplete stereo frame must not be delivered");
            };
            assert_eq!(buffered, 7);
            assert!(late < expected + 20_000_000 + bound);
            assert!(clock.wait_for_more(7, late - 1, buffered).is_ok());
            assert!(clock.wait_for_more(7, late, buffered).is_err());
            assert!(clock.packet(7, late, vec![0x17; CHUNK_BYTES]).is_err());
            assert!(clock.wait_for_more(8, late + 1, 0).is_err());
            let mut eof = &[][..];
            assert!(matches!(chunks.read_from(&mut eof), Err(e) if e.kind() == io::ErrorKind::UnexpectedEof));
            assert!(chunks.0.is_empty());
        }

        let mut clock = SampleClock::after_drain(7, at).unwrap();
        assert!(clock.wait_for_more(7, at + 5_000_000, 0).is_ok());
        assert!(clock.wait_for_more(7, at + 4_999_999, 0).is_err());
        assert!(clock.packet(7, at + 20_000_000, vec![0x17; CHUNK_BYTES]).is_err());
    }

    #[test]
    fn w52_game_pcm_revocation_and_generic_loss_do_not_read_more_bytes() {
        let at = 5_000_000_000;
        for hard_loss in [false, true] {
            let receipt = RecordingAudioReceipt::confirm(
                &Scope(1, 7, 8, "test-output"), 2, owner(), true, Arc::new(|| true),
            ).unwrap();
            let grant = &receipt.0;
            let sample = evidence::sample_route(|| Ok(at), || Ok(()), || Ok(())).unwrap();
            evidence::publish(grant, sample, || Ok(at)).unwrap();
            let mut chunks = PcmChunks::default();
            let mut head = &[0x42; 7][..];
            assert!(matches!(
                delivery::read_if_admitted(grant, || chunks.read_from(&mut head)).unwrap(),
                PcmRead::Partial,
            ));
            if hard_loss {
                // Model the window before the monitor can revoke/purge.
                grant.source_fence.retire(true);
                assert!(grant.current(2));
                assert!(grant.source_fence.observed_reason().is_none());
            } else {
                receipt.clone().revoke();
            }
            assert!(delivery::read_if_admitted::<PcmRead>(grant, || {
                panic!("retired source must not read a subsequent fragment");
            }).is_err());
            assert!(delivery::verify(grant, || Ok(()), || Ok(at + 1)).is_err());
            let mut detached = [0x42; 7];
            assert!(delivery::validate_pcm(&mut detached, || {
                delivery::verify(grant, || Ok(()), || Ok(at + 1))
            }).is_err());
            assert_eq!(detached, [0; 7]); // discarded, never output as samples
            chunks.clear();
            assert!(chunks.0.is_empty());
        }
    }

    #[test]
    fn w52_replay_hard_read_loss_cannot_drain_an_admitted_block_after_stop() {
        let at = 9_000_000_000;
        for kind in [io::ErrorKind::UnexpectedEof, io::ErrorKind::BrokenPipe] {
            let receipt = RecordingAudioReceipt::confirm(
                &Scope(1, 7, 8, "test-output"), 2, owner(), true, Arc::new(|| true),
            ).unwrap();
            let grant = &receipt.0;
            let mut clock = SampleClock::after_drain(2, at).unwrap();
            let mut chunks = PcmChunks::default();
            let mut head = &[0, 0, 1, 0, 0, 0, 0][..];
            assert!(matches!(delivery::read_if_admitted(grant, || {
                clock.observe_read(2, at, || chunks.read_from(&mut head))
            }).unwrap(), PcmRead::Partial));
            let mut signal = PipeSignal(io::ErrorKind::Interrupted);
            assert!(matches!(delivery::read_if_admitted(grant, || {
                clock.observe_read(2, at + 1, || chunks.read_from(&mut signal))
            }).unwrap(), PcmRead::Interrupted));
            assert!(!grant.source_fence.lost());

            let failure = delivery::read_if_admitted(grant, || {
                clock.observe_read(2, at + 2, || {
                    if kind == io::ErrorKind::UnexpectedEof {
                        chunks.read_from(&mut &[][..])
                    } else {
                        chunks.read_from(&mut PipeSignal(kind))
                    }
                })
            });
            // Schedule ordinary Stop as the next operation after the read.
            receipt.revoke();
            assert!(matches!(failure, Err(error) if error.kind() == kind));
            assert!(chunks.0.is_empty());
            assert!(grant.source_fence.lost());
            assert!(grant.source_fence.submit::<()>(true, || {
                panic!("a known hard break must not drain an already admitted block")
            }).is_err());
        }
    }

    #[test]
    fn w52_replay_partial_and_interrupted_reads_cannot_hide_a_timestamp_reset() {
        let at = 9_000_000_000;
        for interrupted in [false, true] {
            let mut clock = SampleClock::after_drain(7, at).unwrap();
            let mut chunks = PcmChunks::default();
            let mut head = &[1, 0, 0, 0, 0, 0, 0][..];
            let seen_at = at + 5_000_000;
            if interrupted {
                assert!(matches!(clock.observe_read(7, seen_at, || {
                    chunks.read_from(&mut PipeSignal(io::ErrorKind::Interrupted))
                }).unwrap(), PcmRead::Interrupted));
            } else {
                assert!(matches!(clock.observe_read(7, seen_at, || {
                    chunks.read_from(&mut head)
                }).unwrap(), PcmRead::Partial));
            }
            assert!(clock.observe_read(7, seen_at - 1, || {
                panic!("no bytes may be obtained after an observed rollback")
            }).is_err());
            assert!(clock.packet(7, at + 20_000_000, vec![0; CHUNK_BYTES]).is_err());

            // Only an independent buffer and clock in a new generation may
            // receive bytes after a reset. No trailing bytes from the old one.
            let mut new_clock = SampleClock::after_drain(8, at).unwrap();
            let mut new_chunks = PcmChunks::default();
            let mut fresh = vec![0; CHUNK_BYTES];
            fresh[..2].copy_from_slice(&[2, 0]);
            fresh[CHUNK_BYTES-2..].copy_from_slice(&[3, 0]);
            let PcmRead::Packet(pcm) = new_clock.observe_read(8, at + 20_000_000, || {
                new_chunks.read_from(&mut fresh.as_slice())
            }).unwrap() else { panic!("the new generation has a complete stereo block") };
            let packet = new_clock.packet(8, at + 20_000_000, pcm).unwrap();
            assert_eq!(packet.pcm, fresh);
            assert_eq!((packet.epoch, packet.pts_ns, packet.end_ns()), (8, at, Some(at + 20_000_000)));
        }
    }

    #[test]
    fn w52_replay_expired_empty_tail_is_lost_at_the_observation() {
        let at = 9_000_000_000;
        let mut clock = SampleClock::after_drain(7, at).unwrap();
        let mut chunks = PcmChunks::default();
        let mut head = &[0, 0, 0, 0, 1, 0, 0][..];
        let fence = PcmSourceFence::default();
        assert!(matches!(fence.observe(|| {
            clock.observe_read(7, at, || chunks.read_from(&mut head))
        }).unwrap(), PcmRead::Partial));
        let limit = at + pcm_frames_ns(1).unwrap() + MAX_FIRST_CLOCK_DRIFT_NS;
        let mut empty = PipeSignal(io::ErrorKind::WouldBlock);
        assert!(matches!(fence.observe(|| {
            clock.observe_read(7, limit, || chunks.read_from(&mut empty))
        }).unwrap(), PcmRead::Empty(7)));
        assert!(fence.observe(|| {
            clock.observe_read(7, limit + 1, || chunks.read_from(&mut empty))
        }).is_err());
        fence.retire(false);
        assert!(fence.lost());
        assert!(fence.submit::<()>(true, || panic!("expired tail must not drain")).is_err());
    }

    #[test]
    fn w47_recording_wake_fence_never_reanchors_silent_video() {
        let origin = WakeFence::observe(4, 1_000_000_000, 1_100_000_020, 1_000_000_040).unwrap();
        let next = WakeFence::observe(4, 1_020_000_000, 1_120_000_025, 1_020_000_040).unwrap();
        assert!(origin.verify(next).is_ok());

        // Playback/capture can appear continuous in compositor MONOTONIC
        // while BOOTTIME alone exposes five seconds of suspended wall time.
        let suspended = WakeFence::observe(4, 1_020_000_000, 6_120_000_020, 1_020_000_040).unwrap();
        assert_eq!(origin.verify(suspended).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        let restarted = WakeFence::observe(5, 1_040_000_000, 6_140_000_025, 1_040_000_040).unwrap();
        assert!(origin.verify(restarted).is_err());
        let fresh = WakeFence::observe(5, 1_060_000_000, 6_160_000_020, 1_060_000_040).unwrap();
        assert!(restarted.verify(fresh).is_ok()); // new authorization, never old PTS
    }

    #[test]
    fn w46_audio_wake_fence_rejects_suspend_before_notification() {
        let initial = WakeFence::observe(7, 1_000_000_000, 1_100_000_020, 1_000_000_040).unwrap();
        let live = WakeFence::observe(7, 1_020_000_000, 1_120_000_030, 1_020_000_045).unwrap();
        assert!(initial.accepts(live));
        // A nominal 20 ms of PCM time elapsed, but the kernel reports over
        // five seconds of additional suspend even before the wake event.
        let slept = WakeFence::observe(7, 1_020_000_000, 6_120_000_020, 1_020_000_040).unwrap();
        assert!(!initial.accepts(slept));
        let reconnected = WakeFence::observe(8, 1_020_000_000, 1_120_000_020, 1_020_000_040).unwrap();
        assert!(!initial.accepts(reconnected));
        assert!(WakeFence::observe(7, 1_000_000_000, 1_100_000_000, 1_003_000_000).is_none());
    }

    fn fixture() -> Vec<Value> {
        fn node(id: u32, serial: u64, client: u32, media: &str, name: &str) -> Value {
            json!({"id":id,"type":"PipeWire:Interface:Node","info":{"props":{
                "object.serial":serial,"client.id":client,"media.class":media,"node.name":name,
                "node.autoconnect":false,"node.dont-fallback":true,
                "node.dont-reconnect":true,"node.dont-move":true,"stream.capture.sink":false
            }}})
        }
        fn client(id: u32, serial: u64, pid: u32) -> Value {
            json!({"id":id,"type":"PipeWire:Interface:Client","info":{"props":{
                "object.serial":serial,"pipewire.sec.pid":pid,"pipewire.sec.uid":1000
            }}})
        }
        fn port(id: u32, serial: u64, node: u32, dir: &str, ch: &str) -> Value {
            json!({"id":id,"type":"PipeWire:Interface:Port","info":{"props":{
                "object.serial":serial,"node.id":node,"port.direction":dir,"audio.channel":ch
            }}})
        }
        fn link(id: u32, serial: u64, from: u32, to: u32) -> Value {
            json!({"id":id,"type":"PipeWire:Interface:Link","info":{
                "output-node-id":11,"output-port-id":from,"input-node-id":21,"input-port-id":to,
                "state":"active","props":{"object.serial":serial}
            }})
        }
        vec![
            client(10, 100, 42),
            node(11, 110, 10, "Stream/Output/Audio", "game"),
            port(12, 120, 11, "out", "FL"),
            port(13, 130, 11, "out", "FR"),
            client(20, 200, 64),
            node(21, 210, 20, "Stream/Input/Audio", "isolated"),
            port(22, 220, 21, "in", "FL"),
            port(23, 230, 21, "in", "FR"),
            link(24, 240, 12, 22),
            link(25, 250, 13, 23),
            client(30, 300, 77),
            node(31, 310, 30, "Audio/Source", "some-source"),
            port(32, 320, 31, "out", "FL"),
        ]
    }

    fn graph_from(entries: &[Value]) -> graph::Graph {
        graph::Graph::parse(&serde_json::to_vec(entries).unwrap()).unwrap()
    }

    #[test]
    fn w12_recording_audio_requires_authenticated_owner_and_unique_playback_not_a_source() {
        let mut entries = fixture();
        let g = graph_from(&entries);
        assert!(g.playback(42, 1000, 110).is_ok());
        assert!(g.playback(42, 1000, 11).is_err()); // graph object ID is not serial
        assert!(g.playback(77, 1000, 310).is_err()); // unrelated Audio/Source
        assert!(g.playback(42, 1001, 110).is_err());
        entries[0]["info"]["props"]["pipewire.sec.pid"] = json!(71);
        entries[1]["info"]["props"]["application.process.id"] = json!(42);
        assert!(graph_from(&entries).playback(42, 1000, 110).is_err());
        entries[0]["info"]["props"]["pipewire.sec.pid"] = json!(42);
        let mut duplicate = entries[1].clone();
        duplicate["id"] = json!(40);
        duplicate["info"]["props"]["object.serial"] = json!(400);
        entries.push(duplicate);
        assert!(graph_from(&entries).playback(42, 1000, 110).is_err());
    }

    #[test]
    fn w52_replay_mono_and_one_sided_stereo_do_not_acquire_a_stereo_route() {
        let entries = fixture();
        assert!(graph_from(&entries).playback(42, 1000, 110).is_ok());
        let mut one_sided = entries.clone();
        one_sided.remove(3); // the authenticated stream has only its FL port
        assert!(graph_from(&one_sided).playback(42, 1000, 110).is_err());

        let mut mono = one_sided;
        mono[2]["info"]["props"]["audio.channel"] = json!("MONO");
        assert!(graph_from(&mono).playback(42, 1000, 110).is_err());
    }

    // Synthetic graph current Format, not captured from a live daemon.
    fn mono_graph_fixture() -> Vec<Value> {
        let mut entries = fixture();
        entries.retain(|e| ![13, 23, 25].contains(&e["id"].as_u64().unwrap()));
        for e in &mut entries {
            match e["id"].as_u64().unwrap() {
                11 | 21 => {
                    let receiver = e["id"] == json!(21);
                    e["info"]["props"]["audio.channels"] = json!(1);
                    e["info"]["props"]["audio.position"] = json!("[ MONO ]");
                    e["info"]["params"]["Format"] = json!([{
                        "mediaType":"audio", "mediaSubtype":"raw",
                        "format": if receiver { "S16LE" } else { "F32P" },
                        "rate": if receiver { 48_000 } else { 44_100 },
                        "channels":1, "position":["MONO"]
                    }]);
                },
                12 | 22 => e["info"]["props"]["audio.channel"] = json!("MONO"),
                _ => (),
            }
        }
        entries
    }

    fn mono_entry(entries: &mut [Value], id: u64) -> &mut Value {
        entries.iter_mut().find(|e| e["id"].as_u64() == Some(id)).unwrap()
    }

    #[test]
    fn w53_m44i_stereo_rate_switch_fences_late_pcm_and_buffered_tail() {
        let start = 8_000_000_000;
        for changed_node in [11, 21] {
            let mut entries = fixture();
            for (node, encoding, rate) in [(11, "F32P", 44_100), (21, "S16LE", 48_000)] {
                mono_entry(&mut entries, node)["info"]["params"]["Format"] = json!([{
                    "mediaType":"audio", "mediaSubtype":"raw", "format":encoding,
                    "channels":2, "position":["FL","FR"], "rate":rate
                }]);
            }
            let original = graph_from(&entries);
            let src = original.playback(42, 1000, 110).unwrap();
            let dst = original.receiver(64, 1000, "isolated").unwrap();
            let pinned = original.source_format(src).unwrap();
            let links = original.check_links(src, dst, 2).unwrap().serials;
            let receipt = RecordingAudioReceipt::confirm(
                &Scope(1, 7, 8, "test-output"), 2, owner(), true, Arc::new(|| true),
            ).unwrap();
            let grant = &receipt.0;
            let probe = |entries: &[Value], now| evidence::sample_route(|| Ok(now), || Ok(()), || {
                let graph = graph_from(entries);
                verify_pinned_graph_observation(&grant.source_fence, true, ||
                    graph.check_active_format(src, dst, pinned.as_ref(), links))
            });
            evidence::publish(grant, probe(&entries, start).unwrap(), || Ok(start)).unwrap();
            // Neither a graph quantum nor an advertised rate is a negotiated change.
            let props = &mut mono_entry(&mut entries, 11)["info"]["props"];
            props["node.latency"] = json!("256/96000");
            mono_entry(&mut entries, 11)["info"]["params"]["EnumFormat"] = json!([{"rate":96_000}]);
            assert!(evidence::refresh(grant, || probe(&entries, start + 1), || Ok(start + 1)));

            let mut clock = SampleClock::after_drain(2, start).unwrap();
            let mut chunks = PcmChunks::for_layout(InputLayout::Stereo);
            let now = start + 20_000_000;
            let bytes = vec![0x73; CHUNK_BYTES];
            let PcmRead::Packet(mut pcm) = delivery::read_if_admitted(grant, ||
                clock.observe_read(2, now, || chunks.read_from(&mut bytes.as_slice()))).unwrap()
                else { panic!("expected original complete block") };
            let mut held = clock.finish_live_read(2, 0, now, None, &mut pcm).unwrap();
            assert_eq!(held.end_ns(), Some(now));
            assert!(matches!(delivery::read_if_admitted(grant, || clock.observe_read(2, now + 1, ||
                chunks.read_from(&mut &[0x72; 7][..]))).unwrap(), PcmRead::Partial));

            // All owner, node, port and link serials are unchanged. Only the
            // current negotiated rate changed, after the old packet was read.
            let old_rate = mono_entry(&mut entries, changed_node)["info"]["params"]["Format"][0]["rate"].clone();
            mono_entry(&mut entries, changed_node)["info"]["params"]["Format"][0]["rate"] = json!(96_000);
            assert!(!evidence::refresh(grant, || probe(&entries, now + 2), || Ok(now + 2)),
                "changed negotiated stereo rate renewed the old stream: node {changed_node}");
            assert!(grant.source_fence.lost());
            assert!(delivery::validate_pcm(&mut held.pcm, ||
                grant.source_fence.submit_generation(held.source_generation, true,
                    || -> io::Result<()> { panic!("late old packet reached writer") })).is_err());
            assert!(held.pcm.iter().all(|b| *b == 0));
            assert!(delivery::finish_stop_tail(grant, 0, &mut clock, || Ok(()), || Ok(now + 3), |admit| {
                assert!(!admit, "old 7-byte fragment must not become a stop tail");
                chunks.clear();
                Ok(None)
            }).is_err());
            assert!(chunks.0.is_empty());
            mono_entry(&mut entries, changed_node)["info"]["params"]["Format"][0]["rate"] = old_rate;
            assert!(evidence::publish(grant, probe(&entries, now + 4).unwrap(), || Ok(now + 4)).is_err());
        }
    }

    #[test]
    fn w53_m44i_stereo_setup_pins_only_current_rate_and_never_rebinds() {
        let mut entries = fixture();
        let g = graph_from(&entries);
        let src = g.playback(42, 1000, 110).unwrap();
        let dst = g.receiver(64, 1000, "isolated").unwrap();
        let links = g.check_links(src, dst, 2).unwrap().serials;
        let mut pinned = g.source_format(src).unwrap();
        assert!(pinned.is_none()); // Existing port-only stereo route, not synthetic rate proof.
        let params = &mut mono_entry(&mut entries, 11)["info"]["params"];
        params["EnumFormat"] = json!([{"mediaType":"audio", "mediaSubtype":"raw", "rate":96_000}]);
        params["Format"] = json!([]);
        graph_from(&entries).pin_setup_format(src, &mut pinned).unwrap();
        assert!(pinned.is_none());
        let valid = json!({"mediaType":"audio", "mediaSubtype":"raw", "rate":44_100});
        mono_entry(&mut entries, 11)["info"]["params"]["Format"] = json!([valid.clone()]);
        graph_from(&entries).pin_setup_format(src, &mut pinned).unwrap();
        assert!(pinned.is_some());
        graph_from(&entries).check_active_format(src, dst, pinned.as_ref(), links).unwrap();
        for bad in [Value::Null, json!([]), json!([valid.clone(), valid.clone()]),
            json!([{"mediaType":"audio","mediaSubtype":"raw","rate":{"min":44_100,"max":96_000}}]),
            json!([{"mediaType":"audio","mediaSubtype":"raw","rate":48_000}])] {
            let old = pinned.clone();
            mono_entry(&mut entries, 11)["info"]["params"]["Format"] = bad;
            let g = graph_from(&entries);
            assert!(g.pin_setup_format(src, &mut pinned).is_err());
            assert_eq!(pinned, old);
            assert!(g.check_pinned_format_state(src, dst, pinned.as_ref(), links).is_err());
        }
    }

    #[test]
    fn w52_replay_mono_requires_current_format_and_exclusive_single_link() {
        let entries = mono_graph_fixture();
        let graph = graph_from(&entries);
        let src = graph.playback(42, 1000, 110).unwrap();
        let dst = graph.receiver(64, 1000, "isolated").unwrap();
        assert_eq!(src.layout, InputLayout::Mono);
        assert_eq!(dst.layout, InputLayout::Mono);
        assert_eq!(InputLayout::Mono.channel_args(), ["--channels=1", "--channel-map=mono"]);
        assert_eq!(InputLayout::Stereo.channel_args(), ["--channels=2", "--channel-map=FL,FR"]);
        assert_eq!((src.ids, dst.ids), ([12,0], [22,0]));
        let pinned = graph.source_format(src).unwrap();
        assert!(pinned.is_some());
        let links = graph.check_links(src, dst, 1).unwrap().serials;
        assert_eq!(links, [240,0]);
        graph.check_active_format(src, dst, pinned.as_ref(), links).unwrap();
        assert!(graph.check_links(src, dst, 0).is_err());
        assert!(graph.check_links(src, dst, 2).is_err());

        // Labels/capability advertisements, missing negotiated format,
        // conflicting channel count, one-sided stereo and extra ports do
        // not acquire mono authority.
        for fault in 0..8 {
            let mut broken = entries.clone();
            match fault {
                0 => {
                    let node = mono_entry(&mut broken, 11);
                    node["info"]["params"]["EnumFormat"] = node["info"]["params"]["Format"].clone();
                    node["info"]["params"]["Format"] = Value::Null;
                },
                1 => mono_entry(&mut broken, 11)["info"]["params"]["Format"][0]["channels"] = json!(2),
                2 => mono_entry(&mut broken, 11)["info"]["params"]["Format"][0]["position"] = json!(["FL"]),
                3 => mono_entry(&mut broken, 12)["info"]["props"]["audio.channel"] = json!("FL"),
                4 => mono_entry(&mut broken, 11)["info"]["props"]["audio.position"] = json!(["FL","FR"]),
                5 => {
                    let mut extra = mono_entry(&mut broken, 12).clone();
                    extra["id"] = json!(99);
                    extra["info"]["props"]["object.serial"] = json!(990);
                    extra["info"]["props"]["audio.channel"] = json!("FR");
                    broken.push(extra);
                },
                6 => {
                    let mut extra = mono_entry(&mut broken, 12).clone();
                    extra["id"] = json!(99); // same port serial under another object ID
                    extra["info"]["props"]["node.id"] = json!(31);
                    broken.push(extra);
                },
                _ => mono_entry(&mut broken, 10)["info"]["props"]["pipewire.sec.pid"] = json!(77),
            }
            assert!(graph_from(&broken).playback(42, 1000, 110).is_err(), "source fault {fault}");
        }
        for fault in 0..6 {
            let mut broken = entries.clone();
            match fault {
                0 => mono_entry(&mut broken, 21)["info"]["params"]["Format"] = Value::Null,
                1 => mono_entry(&mut broken, 21)["info"]["params"]["Format"][0]["format"] = json!("F32P"),
                2 => mono_entry(&mut broken, 21)["info"]["params"]["Format"][0]["rate"] = json!(44_100),
                3 => mono_entry(&mut broken, 21)["info"]["params"]["Format"][0]["position"] = json!(["FR"]),
                4 => mono_entry(&mut broken, 21)["info"]["params"]["Format"][0]["channels"] = json!(2),
                _ => mono_entry(&mut broken, 21)["info"]["props"]["node.autoconnect"] = json!(true),
            }
            let g = graph_from(&broken);
            assert!(g.receiver(64, 1000, "isolated").and_then(|target|
                g.check_active_format(src, target, pinned.as_ref(), links)).is_err(), "receiver fault {fault}");
        }
        let mut mixed = entries.clone();
        let mut extra = mono_entry(&mut mixed, 24).clone();
        extra["id"] = json!(29);
        extra["info"]["props"]["object.serial"] = json!(290);
        extra["info"]["output-node-id"] = json!(31);
        extra["info"]["output-port-id"] = json!(32);
        mixed.push(extra);
        assert!(graph_from(&mixed).check_links(src, dst, 1).is_err()); // unrelated microphone/source
        let mut duplicate = entries.clone();
        let mut same_name = mono_entry(&mut duplicate, 21).clone();
        same_name["id"] = json!(41);
        same_name["info"]["props"]["object.serial"] = json!(410);
        duplicate.push(same_name);
        assert!(graph_from(&duplicate).receiver(64, 1000, "isolated").is_err());
        mono_entry(&mut duplicate, 41)["info"]["props"]["node.name"] = json!("another-private-stream");
        assert!(graph_from(&duplicate).receiver(64, 1000, "isolated").is_err());
        let mut microphone = entries.clone();
        let format = mono_entry(&mut microphone, 11)["info"]["params"]["Format"].clone();
        mono_entry(&mut microphone, 31)["info"]["params"]["Format"] = format;
        mono_entry(&mut microphone, 32)["info"]["props"]["audio.channel"] = json!("MONO");
        assert!(graph_from(&microphone).playback(77, 1000, 310).is_err());
        // A mono source cannot route into the old two-channel receiver.
        let stereo = graph_from(&fixture()).receiver(64, 1000, "isolated").unwrap();
        assert!(graph.check_links(src, stereo, 1).is_err());
    }

    #[test]
    fn w52_replay_mono_layout_format_and_owner_changes_retire_existing_pcm() {
        const START: u64 = 5_000_000_000;
        for fault in 0..8 {
            let mut entries = mono_graph_fixture();
            let initial = graph_from(&entries);
            let src = initial.playback(42, 1000, 110).unwrap();
            let dst = initial.receiver(64, 1000, "isolated").unwrap();
            let format = initial.source_format(src).unwrap();
            let links = initial.check_links(src, dst, 1).unwrap().serials;
            let probe = |entries: &[Value], time| evidence::sample_route(
                || Ok(time), || Ok(()), || {
                    let g = graph_from(entries);
                    if g.playback(42, 1000, 110)? != src || g.receiver(64, 1000, "isolated")? != dst {
                        return Err(denied("game audio route generation changed"));
                    }
                    g.check_active_format(src, dst, format.as_ref(), links)
                });
            let receipt = RecordingAudioReceipt::confirm(
                &Scope(1, 7, 8, "test-output"), 2, owner(), true, Arc::new(|| true),
            ).unwrap();
            let grant = &receipt.0;
            evidence::publish(grant, probe(&entries, START).unwrap(), || Ok(START)).unwrap();
            let mut held = vec![0x37; CHUNK_BYTES];
            let mut chunks = PcmChunks::for_layout(InputLayout::Mono);
            assert!(matches!(delivery::read_if_admitted(grant, || chunks.read_from(&mut &[1,2,3][..])).unwrap(),
                PcmRead::Partial));
            match fault {
                0 => mono_entry(&mut entries, 11)["info"]["params"]["Format"][0]["rate"] = json!(48_000),
                1 => mono_entry(&mut entries, 21)["info"]["params"]["Format"][0]["format"] = json!("F32P"),
                2 => mono_entry(&mut entries, 12)["info"]["props"]["audio.channel"] = json!("FL"),
                3 => mono_entry(&mut entries, 24)["info"]["state"] = json!("paused"),
                4 => mono_entry(&mut entries, 20)["info"]["props"]["pipewire.sec.pid"] = json!(77),
                5 => mono_entry(&mut entries, 21)["info"]["props"]["object.serial"] = json!(999),
                6 => mono_entry(&mut entries, 11)["info"]["params"]["Format"][0]["format"] = json!("S16LE"),
                _ => mono_entry(&mut entries, 24)["info"]["props"]["object.serial"] = json!(241),
            }
            let now = START + 20_000_000;
            assert!(!evidence::refresh(grant, || probe(&entries, now), || Ok(now)), "fault {fault}");
            assert!(grant.source_fence.lost());
            assert!(delivery::read_if_admitted::<PcmRead>(grant, || panic!("lost mono stream read")).is_err());
            assert!(delivery::validate_pcm(&mut held, || delivery::verify(grant, || Ok(()), || Ok(now))).is_err());
            assert!(held.iter().all(|&b| b == 0));
            chunks.clear();
            assert!(chunks.0.is_empty());
            // Restoring old labels/format is not a new admission.
            assert!(evidence::publish(grant, probe(&mono_graph_fixture(), now + 1).unwrap(), || Ok(now + 1)).is_err());
            assert!(!grant.current(2));
        }
    }

    #[test]
    fn w52_replay_mono_odd_fragments_duplicate_samples_on_thirty_second_clock() {
        let at = 9_000_000_000;
        let mut clock = SampleClock::after_drain(7, at).unwrap();
        let mut chunks = PcmChunks::for_layout(InputLayout::Mono);
        let mut pts = at;
        for block in 0..1500u32 {
            let raw: Vec<_> = (0..960u32).flat_map(|i| {
                let sample = (i.wrapping_mul(71).wrapping_add(block * 97) as i16).to_le_bytes();
                sample
            }).collect();
            assert_eq!(raw.len(), 1920);
            let cut = if block % 2 == 0 { 17 } else { 1451 };
            assert!(matches!(clock.observe_read(7, pts, || chunks.read_from(&mut &raw[..1])).unwrap(), PcmRead::Partial));
            assert!(matches!(clock.observe_read(7, pts + 1, || chunks.read_from(&mut PipeSignal(io::ErrorKind::Interrupted))).unwrap(),
                PcmRead::Interrupted));
            let PcmRead::Empty(buffered) = clock.observe_read(7, pts + 2, ||
                chunks.read_from(&mut PipeSignal(io::ErrorKind::WouldBlock))).unwrap() else { panic!("odd byte cannot be a sample") };
            assert_eq!(buffered, 0);
            assert!(matches!(clock.observe_read(7, pts + 10_000_000, ||
                chunks.read_from(&mut &raw[1..cut])).unwrap(), PcmRead::Partial));
            let PcmRead::Empty(buffered) = clock.observe_read(7, pts + 10_000_001, ||
                chunks.read_from(&mut PipeSignal(io::ErrorKind::WouldBlock))).unwrap() else { panic!("incomplete packet") };
            assert_eq!(buffered, (cut / 2) * 4);
            let now = pts + 20_000_000;
            let PcmRead::Packet(pcm) = clock.observe_read(7, now, ||
                chunks.read_from(&mut &raw[cut..])).unwrap() else { panic!("full mono input") };
            assert_eq!(pcm.len(), CHUNK_BYTES);
            for (sample, frame) in raw.chunks_exact(2).zip(pcm.chunks_exact(4)) {
                assert_eq!(sample, &frame[..2]);
                assert_eq!(sample, &frame[2..]);
            }
            let packet = clock.packet(7, now, pcm).unwrap();
            assert_eq!(packet.pts_ns, pts);
            pts = packet.end_ns().unwrap();
        }
        assert_eq!(pts - at, 30_000_000_000);
    }

    #[test]
    fn w52_replay_mono_gap_and_old_layout_do_not_cross_pcm_epoch() {
        let at = 9_000_000_000;
        let mut clock = SampleClock::after_drain(7, at).unwrap();
        let mut chunks = PcmChunks::for_layout(InputLayout::Mono);
        assert!(matches!(clock.observe_read(7, at, || chunks.read_from(&mut &[1,2,3][..])).unwrap(), PcmRead::Partial));
        let limit = at + pcm_frames_ns(1).unwrap() + MAX_FIRST_CLOCK_DRIFT_NS;
        let mut empty = PipeSignal(io::ErrorKind::WouldBlock);
        assert!(matches!(clock.observe_read(7, limit, || chunks.read_from(&mut empty)).unwrap(), PcmRead::Empty(4)));
        assert!(clock.observe_read(7, limit + 1, || chunks.read_from(&mut empty)).is_err());
        assert!(clock.observe_read(8, limit + 2, || panic!("old generation read")).is_err());
        assert!(clock.packet(7, limit + 2, vec![0; CHUNK_BYTES]).is_err());
        assert!(matches!(chunks.read_from(&mut &[][..]), Err(e) if e.kind() == io::ErrorKind::UnexpectedEof));
        assert!(chunks.0.is_empty());
        // Independent new stereo admission, never reinterpret a mono tail.
        let mut fresh = PcmChunks::for_layout(InputLayout::Stereo);
        let mut new_clock = SampleClock::after_drain(8, at).unwrap();
        let raw = vec![0x51; CHUNK_BYTES];
        let PcmRead::Packet(pcm) = fresh.read_from(&mut raw.as_slice()).unwrap() else { panic!("stereo frame") };
        assert_eq!(pcm, raw);
        assert_eq!(new_clock.packet(8, at+20_000_000, pcm).unwrap().end_ns(), Some(at+20_000_000));
    }

    #[test]
    fn w12_recording_audio_rejects_default_receiver_foreign_and_recycled_links() {
        let mut entries = fixture();
        let g = graph_from(&entries);
        let src = g.playback(42, 1000, 110).unwrap();
        let dst = g.receiver(64, 1000, "isolated").unwrap();
        let links = g.check_links(src, dst, 2).unwrap().serials;
        assert_eq!(links, [240, 250]);
        assert!(g.check_links(src, dst, 0).is_err());
        entries[5]["info"]["props"]["node.autoconnect"] = json!(true);
        assert!(graph_from(&entries).receiver(64, 1000, "isolated").is_err());
        entries[5]["info"]["props"]["node.autoconnect"] = json!(false);
        entries[8]["info"]["output-node-id"] = json!(31);
        entries[8]["info"]["output-port-id"] = json!(32);
        assert!(graph_from(&entries).check_links(src, dst, 2).is_err());
        entries[8]["info"]["output-node-id"] = json!(11);
        entries[8]["info"]["output-port-id"] = json!(12);
        entries[8]["info"]["props"]["object.serial"] = json!(241);
        assert_ne!(
            graph_from(&entries).check_links(src, dst, 2).unwrap().serials,
            links
        );
        entries[2]["info"]["props"]["object.serial"] = json!(999);
        assert_ne!(graph_from(&entries).playback(42, 1000, 110).unwrap(), src);
    }

    #[test]
    fn w52_recording_audio_only_ordinary_stop_can_drain_an_admitted_block() {
        let ordinary = PcmSourceFence::default();
        ordinary.submit(false, || Ok(())).unwrap();
        ordinary.retire(false);
        assert!(ordinary.submit(false, || -> io::Result<()> { panic!("stopped receiver admits no new bytes") }).is_err());
        ordinary.retire(true); // normal receiver teardown is not retroactive loss
        assert!(!ordinary.lost());
        ordinary.submit(true, || Ok(())).unwrap();

        let replaced = PcmSourceFence::default();
        replaced.retire(true);
        replaced.retire(false); // racing ordinary cover cannot clear observed loss
        assert!(replaced.lost());
        for already_admitted in [false, true] {
            assert!(replaced.submit(already_admitted, || -> io::Result<()> { panic!("lost route reaches mux") }).is_err());
        }
    }

    #[test]
    fn w51_recording_audio_observed_link_pause_retires_pending_pcm() {
        const START: u64 = 5_000_000_000;
        for channel in [8usize, 9] {
            let mut entries = fixture();
            let graph = graph_from(&entries);
            let src = graph.playback(42, 1000, 110).unwrap();
            let dst = graph.receiver(64, 1000, "isolated").unwrap();
            let pinned = graph.check_links(src, dst, 2).unwrap().serials;
            let probe = |entries: &[Value], time| {
                evidence::sample_route(
                    || Ok(time),
                    || Ok(()),
                    || graph_from(entries).check_links(src, dst, 2)?.require_active(pinned),
                )
            };
            let receipt = RecordingAudioReceipt::confirm(
                &Scope(1, 7, 8, "test-output"),
                2,
                owner(),
                true,
                Arc::new(|| true),
            )
            .unwrap();
            let grant = &receipt.0;
            evidence::publish(grant, probe(&entries, START).unwrap(), || Ok(START)).unwrap();

            let mut pending = vec![0x35; CHUNK_BYTES];
            assert!(delivery::verify(grant, || Ok(()), || Ok(START + 20_000_000)).is_ok());
            entries[channel]["info"]["state"] = json!("paused");
            assert_eq!(
                graph_from(&entries).check_links(src, dst, 2).unwrap().serials,
                pinned
            );
            let observed = START + 40_000_000;
            assert!(!evidence::refresh(grant, || probe(&entries, observed), || Ok(observed)));
            receipt.revoke(); // an ordinary stop arrives after the known graph fault
            assert!(grant.source_fence.lost());
            assert!(grant.source_fence.submit(true, || -> io::Result<()> {
                panic!("same already-admitted PCM must not drain a known lost route")
            }).is_err());
            assert!(delivery::validate_pcm(&mut pending, || {
                delivery::verify(grant, || Ok(()), || Ok(observed))
            })
            .is_err());
            assert!(pending.iter().all(|byte| *byte == 0));

            entries[channel]["info"]["state"] = json!("active");
            let resumed = observed + 20_000_000;
            let later = probe(&entries, resumed).unwrap();
            assert!(evidence::publish(grant, later, || Ok(resumed)).is_err());
            assert!(!grant.current(2));
        }
    }

    #[test]
    fn w53_m43v_fragmented_silence_then_idle_gap_keeps_pcm_episodes_separate() {
        let epoch = 7;
        let origin = 9_000_000_000;
        let block_ns = 20_000_000;
        for layout in [InputLayout::Stereo, InputLayout::Mono] {
            let fence = PcmSourceFence::default();
            let mut clock = SampleClock::after_drain(epoch, origin).unwrap();
            let mut chunks = PcmChunks::for_layout(layout);
            let silence = vec![0; layout.chunk_bytes()];
            let mut end = origin;
            for block in 0..12 {
                // Positive byte counts, not amplitudes, distinguish complete
                // silent frames from the empty observation between fragments.
                let cut = if block % 2 == 0 { 7 } else { 31 };
                let mut prefix = &silence[..cut];
                let mut suffix = &silence[cut..];
                assert!(matches!(clock.observe_read(epoch, end + 1, ||
                    chunks.read_from(&mut prefix)).unwrap(), PcmRead::Partial));
                let PcmRead::Empty(buffered) = clock.observe_read(epoch, end + 2,
                    || chunks.read_from(&mut PipeSignal(io::ErrorKind::WouldBlock)))
                    .unwrap() else { panic!("zero-valued short read remains buffered") };
                assert_eq!(buffered / FRAME_BYTES, cut / layout.frame_bytes());
                let PcmRead::Packet(mut pcm) = clock.observe_read(epoch, end + block_ns,
                    || chunks.read_from(&mut suffix)).unwrap()
                    else { panic!("complete silent block is real audio") };
                let silent = fence.observe_generation(Some(0), || {
                    clock.finish_live_read(epoch, 0, end + block_ns, None, &mut pcm)
                }).unwrap();
                assert_eq!((silent.epoch, silent.source_generation, silent.pts_ns),
                    (epoch, 0, end));
                assert_eq!(silent.pcm, vec![0; CHUNK_BYTES]);
                end = silent.end_ns().unwrap();
            }
            assert_eq!(end, origin + 12 * block_ns);

            // An odd, nonzero old prefix makes any unintended reuse observable.
            // A one-nanosecond gap beyond the completed-frame boundary must not
            // be mistaken for either silent audio or another admitted block.
            let mut stale = &[0x72; 7][..];
            assert!(matches!(clock.observe_read(epoch, end + 1,
                || chunks.read_from(&mut stale)).unwrap(), PcmRead::Partial));
            let cutoff = end + pcm_frames_ns(7 / layout.frame_bytes()).unwrap()
                + MAX_CLOCK_DRIFT_NS;
            assert!(matches!(clock.observe_read(epoch, cutoff,
                || chunks.read_from(&mut PipeSignal(io::ErrorKind::WouldBlock))).unwrap(),
                PcmRead::Empty(_)));
            let gap = cutoff + 1;
            assert!(matches!(clock.observe_read(epoch, gap,
                || chunks.read_from(&mut PipeSignal(io::ErrorKind::WouldBlock))),
                Err(e) if e.kind() == io::ErrorKind::TimedOut));
            assert_eq!(clock.next_pts_ns, end);
            assert!(clock.observe_read(epoch, gap + 1,
                || panic!("retired clock must not accept a late burst")).is_err());

            // Supply the explicit same-source pause and fresh monitor proof that
            // the backend must obtain; an idle pipe alone cannot seed a clock.
            fence.pause(gap, false, Some(0), || { chunks.clear(); true }).unwrap();
            assert!(fence.monitor_active_plan(gap + 1, gap + 1).is_err());
            fence.pause(gap + 2, true, None, || true).unwrap();
            let action = fence.monitor_active_plan(gap + 3, gap + 3).unwrap();
            let anchor = gap + 30_000_000;
            fence.commit_monitor_active(action, Some(anchor), || Ok(())).unwrap();
            let proof = fence.proved_rejoin_block(0, anchor, || true).unwrap();
            assert_eq!(fence.active_stamp().unwrap(), Some((1, anchor)));
            assert!(fence.submit_generation::<()>(0, true,
                || panic!("discarded episode cannot reenter the writer")).is_err());

            let mut fresh_clock = SampleClock::after_drain(epoch, anchor).unwrap();
            let input = vec![0x19; layout.chunk_bytes()];
            let mut incoming = input.as_slice();
            let PcmRead::Packet(mut pcm) = fresh_clock.observe_read(epoch, anchor + block_ns,
                || chunks.read_from(&mut incoming)).unwrap()
                else { panic!("no previous prefix may remain after the pause") };
            let fresh = fence.observe_generation(Some(1), || {
                fresh_clock.finish_live_read(epoch, 1, anchor + block_ns, Some(proof), &mut pcm)
            }).unwrap();
            assert_eq!((fresh.epoch, fresh.source_generation, fresh.pts_ns, fresh.end_ns()),
                (epoch, 1, anchor, Some(anchor + block_ns)));
            assert!(incoming.is_empty(), "fresh bytes must not be displaced by the old prefix");
            assert_eq!(fresh.pcm, vec![0x19; CHUNK_BYTES]);
            fence.submit_generation(1, false, || Ok(())).unwrap();
        }
    }

    #[test]
    fn m24k_pcm_readback_distinguishes_pause_short_tail_and_terminal_loss() {
        let fence = PcmSourceFence::default();
        let origin = 5_000_000_000;
        let frames_per_block_ns = 20_000_000;
        let mut clock = SampleClock::after_drain(7, origin).unwrap();
        let mut chunks = PcmChunks::for_layout(InputLayout::Stereo);
        let mut last_end = origin;
        for _ in 0..1499 {
            // Actual accepted zero-valued S16LE frames are audio, not loss.
            let block = [0; CHUNK_BYTES];
            let PcmRead::Packet(bytes) = chunks.read_from(&mut &block[..]).unwrap() else {
                panic!("complete synthetic receiver block");
            };
            let packet = clock.packet(7, last_end + frames_per_block_ns, bytes).unwrap();
            assert_eq!(packet.pts_ns, last_end);
            last_end = packet.end_ns().unwrap();
        }
        let video_end = origin + 30_000_000_000;
        assert_eq!(video_end - last_end, frames_per_block_ns);
        let half = [0x32; CHUNK_BYTES / 2];
        assert!(matches!(chunks.read_from(&mut &half[..]).unwrap(), PcmRead::Partial));
        assert_eq!(chunks.read_from(&mut io::empty()).err().unwrap().kind(), io::ErrorKind::UnexpectedEof);
        assert!(chunks.0.is_empty());
        assert_eq!(video_end - last_end, frames_per_block_ns);
        assert_eq!(fence.readback_generation(false, || true), Ok(Some(0)));
        assert_eq!(fence.readback_generation(false, || false), Ok(None));
        let busy = fence.state.lock().unwrap();
        assert_eq!(fence.readback_generation(false, || panic!("busy fence")), Ok(None));
        drop(busy);

        let pause = video_end + 1;
        fence.pause(pause, true, Some(0), || true).unwrap();
        for cover in [false, true] {
            assert_eq!(fence.readback_generation(cover, || panic!("paused proof")), Ok(None));
        }
        let anchor = pause + 400_000_000;
        fence.resume(anchor).unwrap();
        assert_eq!(fence.readback_generation(false, || true), Ok(Some(1)));
        assert!(fence.submit_generation(0, true, || -> io::Result<()> {
            panic!("discarded short tail cannot reenter mux");
        }).is_err());
        let packet = SampleClock::after_drain(7, anchor).unwrap()
            .packet(7, anchor + frames_per_block_ns, vec![0; CHUNK_BYTES]).unwrap();
        assert_eq!(packet.pts_ns, anchor);
        fence.retire(false);
        assert_eq!(fence.readback_generation(false, || true), Ok(None));
        assert_eq!(fence.readback_generation(true, || false), Ok(Some(1)));

        let other = PcmSourceFence::default();
        other.retire(true);
        assert_eq!(other.readback_generation(true, || true), Err("Game audio recording failed"));
        fence.retire_observed_source_loss("game playback changed audio output");
        for cover in [false, true] {
            assert_eq!(fence.readback_generation(cover, || true), Err("game playback changed audio output"));
        }
        assert_eq!(other.readback_generation(true, || true), Err("Game audio recording failed"));
    }

    #[test]
    fn w52_recording_explicit_pinned_pause_rejoins_only_fresh_episode() {
        let start=5_000_000_000;
        let receipt=RecordingAudioReceipt::confirm(&Scope(1,7,8,"test-output"),2,owner(),true,Arc::new(||true)).unwrap();
        let grant=&receipt.0;
        let mut entries=fixture();
        let graph=graph_from(&entries);
        let src=graph.playback(42,1000,110).unwrap();
        let dest=graph.receiver(64,1000,"isolated").unwrap();
        let links=graph.check_links(src,dest,2).unwrap().serials;
        let format=graph.source_format(src).unwrap();
        let proof=|at|evidence::sample_route(||Ok(at),||Ok(()),||Ok(())).unwrap();
        evidence::publish(grant,proof(start),||Ok(start)).unwrap();
        assert_eq!(grant.source_fence.active_stamp().unwrap(),Some((0,0)));
        let mut clock=SampleClock::after_drain(2,start).unwrap();
        let old=clock.packet(2,start+20_000_000,vec![0x51;CHUNK_BYTES]).unwrap();
        entries[8]["info"]["state"]=json!("paused");
        assert!(!graph_from(&entries).check_pinned_format_state(src,dest,format.as_ref(),links).unwrap());
        let pause=start+40_000_000;
        assert!(grant.source_fence.pause(pause,false,Some(0),||grant.route_evidence.suspend(pause)).unwrap());
        assert!(grant.source_fence.active_stamp().unwrap().is_none());
        assert!(!grant.source_fence.can_resume(pause+1)); // idle alone insufficient
        assert!(!grant.source_fence.rebuilding(pause+1,||panic!("unproved pause queried live proof")));
        assert!(grant.source_fence.resume(pause+1).is_err());
        assert!(grant.source_fence.pause(pause+1,true,None,||grant.route_evidence.suspend(pause+1)).unwrap());
        assert!(grant.source_fence.rebuilding(pause+2,||panic!("proved pause queried current route")));
        assert!(!grant.source_fence.rebuilding(pause+AUDIO_REJOIN_LIMIT_NS+1,||false));
        assert!(grant.source_fence.superseded(old.source_generation));
        for admitted in [false,true] {
            assert!(grant.source_fence.submit_generation(old.source_generation,admitted,||->io::Result<()>{panic!("old packet enters mux")}).is_err());
        }
        let mut changed=entries.clone();changed[8]["info"]["props"]["object.serial"]=json!(999);
        assert!(graph_from(&changed).check_pinned_format_state(src,dest,format.as_ref(),links).is_err());
        entries[8]["info"]["state"]=json!("active");
        assert!(graph_from(&entries).check_pinned_format_state(src,dest,format.as_ref(),links).unwrap());
        let anchor=start+310_000_000;
        assert!(grant.source_fence.can_resume(anchor));
        evidence::publish(grant,proof(anchor),||Ok(anchor)).unwrap();
        grant.source_fence.resume(anchor).unwrap();
        assert_eq!(grant.source_fence.active_stamp().unwrap(),Some((1,anchor)));
        assert!(grant.source_fence.rebuilding(anchor,||true));
        assert!(!grant.source_fence.rebuilding(anchor,||false)); // current unknown proof is not a recovery
        let fresh=SampleClock::after_drain(2,anchor).unwrap().packet(2,anchor+20_000_000,vec![0x66;CHUNK_BYTES]).unwrap();
        assert_eq!(fresh.pts_ns,anchor);
        assert_eq!(fresh.pts_ns-old.end_ns().unwrap(),290_000_000);
        assert!(grant.source_fence.submit_generation(0,true,||->io::Result<()>{panic!("late old packet enters new episode")}).is_err());
        grant.source_fence.submit_generation(1,false,||Ok(())).unwrap();
    }

    #[test]
    fn w53_m43b_active_monitor_proof_cannot_cross_a_pcm_pause() {
        use std::cell::Cell;

        let start = 5_000_000_000;
        let pause = start + 30_000_000;
        let anchor = start + 70_000_000;
        let receipt = RecordingAudioReceipt::confirm(
            &Scope(1, 7, 8, "test-output"), 2, owner(), true, Arc::new(|| true),
        ).unwrap();
        let grant = &receipt.0;
        let mut entries = mono_graph_fixture();
        let graph = graph_from(&entries);
        let source = graph.playback(42, 1000, 110).unwrap();
        let dest = graph.receiver(64, 1000, "isolated").unwrap();
        let links = graph.check_links(source, dest, 1).unwrap().serials;
        let format = graph.source_format(source).unwrap();
        let sample = |entries: &[Value], at| evidence::sample_route(|| Ok(at), || Ok(()), || {
            graph_from(entries).check_active_format(source, dest, format.as_ref(), links)
        }).unwrap();
        evidence::publish(grant, sample(&entries, start), || Ok(start)).unwrap();
        let mut chunks = PcmChunks::for_layout(InputLayout::Mono);
        assert!(matches!(chunks.read_from(&mut &[1, 2, 3][..]).unwrap(), PcmRead::Partial));

        // The receiver reports no progress just before an in-flight active
        // probe commits. A pause invalidates both its pending bytes and proof.
        let calls = Cell::new(0);
        evidence::monitor_active(grant, sample(&entries, start + 10_000_000), || {
            let n = calls.get();
            calls.set(n + 1);
            if n == 1 {
                assert!(grant.source_fence.pause(pause, false, Some(0), || {
                    grant.route_evidence.suspend(pause)
                }).unwrap());
            }
            Ok(pause + 1)
        }, || panic!("old refresh cannot drain"), || panic!("old refresh cannot reauthorize")).unwrap();
        assert_eq!(grant.route_evidence.load(), 0);
        assert_eq!(grant.source_fence.readback_generation(false, || true), Ok(None));
        assert!(grant.source_fence.submit_generation(0, true, || -> io::Result<()> {
            panic!("old admitted PCM cannot reach mux")
        }).is_err());

        // The actual matching link is then explicitly observed paused.
        mono_entry(&mut entries, 24)["info"]["state"] = json!("paused");
        assert!(!graph_from(&entries).check_pinned_format_state(source, dest, format.as_ref(), links).unwrap());
        assert!(grant.source_fence.pause(pause + 2, true, Some(1), || {
            chunks.clear();
            grant.route_evidence.suspend(pause + 2)
        }).unwrap());
        assert!(chunks.0.is_empty());

        mono_entry(&mut entries, 24)["info"]["state"] = json!("active");
        // At/before the original pause boundary the returned success cannot
        // re-anchor even once the separate explicit pause was proved.
        for old_at in [pause - 1, pause] {
            evidence::monitor_active(grant, sample(&entries, old_at), || Ok(pause + 3),
                || panic!("late active reply cannot drain"),
                || panic!("late active reply cannot reauthorize")).unwrap();
        }
        assert_eq!(grant.route_evidence.load(), 0);
        assert_eq!(grant.source_fence.readback_generation(true, || true), Ok(None));

        let fresh = pause + 4;
        let drained = Cell::new(false);
        evidence::monitor_active(grant, sample(&entries, fresh), || {
            Ok(if drained.get() { anchor } else { fresh })
        }, || { drained.set(true); Ok(()) }, || Ok(())).unwrap();
        assert!(drained.get());
        assert_eq!(grant.source_fence.active_stamp().unwrap(), Some((1, anchor)));
        assert_eq!(grant.route_evidence.load(), fresh);
        assert_eq!(grant.source_fence.readback_generation(false, || true), Ok(Some(1)));

        evidence::monitor_active(grant, sample(&entries, pause - 1), || Ok(anchor + 1),
            || panic!("old reply cannot drain new episode"), || panic!("old reply cannot reauthorize")).unwrap();
        assert_eq!(grant.route_evidence.load(), fresh);
        let mono = [0x24; CHUNK_BYTES / 2];
        let mut clock = SampleClock::after_drain(2, anchor).unwrap();
        let proof = grant.source_fence.proved_rejoin_block(0, anchor + 1,
            || evidence::fresh(grant.route_evidence.load(), anchor + 1)).unwrap();
        let step = grant.source_fence.observe_generation(Some(1),
            || clock.observe_read(2, anchor + 1, || chunks.read_from(&mut &mono[..]))).unwrap();
        let PcmRead::Packet(mut stereo) = step else {
            panic!("complete new synthetic mono block");
        };
        let packet = grant.source_fence.observe_generation(Some(1),
            || clock.finish_live_read(2, 1, anchor + 20_000_000, Some(proof), &mut stereo)).unwrap();
        assert_eq!(packet.source_generation, 1);
        assert_eq!(packet.pts_ns, anchor);
        assert_eq!(packet.end_ns(), Some(anchor + 20_000_000));
        let mut sink = Vec::new();
        grant.source_fence.submit_generation(packet.source_generation, false, || {
            sink.extend_from_slice(&packet.pcm);
            Ok(())
        }).unwrap();
        assert_eq!(sink, vec![0x24; CHUNK_BYTES]);
    }

    #[test]
    fn w53_m43b_recovery_rejects_recycled_endpoint_and_changed_format() {
        let start = 5_000_000_000;
        for fault in 0..6 {
            let receipt = RecordingAudioReceipt::confirm(
                &Scope(1, 7, 8, "test-output"), 2, owner(), true, Arc::new(|| true),
            ).unwrap();
            let grant = &receipt.0;
            let mut entries = mono_graph_fixture();
            let graph = graph_from(&entries);
            let source = graph.playback(42, 1000, 110).unwrap();
            let dest = graph.receiver(64, 1000, "isolated").unwrap();
            let links = graph.check_links(source, dest, 1).unwrap().serials;
            let format = graph.source_format(source).unwrap();
            let paused_at = start + 20_000_000;
            mono_entry(&mut entries, 24)["info"]["state"] = json!("paused");
            assert!(!graph_from(&entries).check_pinned_format_state(source, dest, format.as_ref(), links).unwrap());
            assert!(grant.source_fence.pause(paused_at, true, Some(0), || grant.route_evidence.suspend(paused_at)).unwrap());
            mono_entry(&mut entries, 24)["info"]["state"] = json!("active");
            let good = entries.clone();
            match fault {
                0 => mono_entry(&mut entries, 21)["info"]["props"]["object.serial"] = json!(219),
                1 => mono_entry(&mut entries, 11)["info"]["params"]["Format"][0]["rate"] = json!(48_000),
                2 => mono_entry(&mut entries, 21)["info"]["params"]["Format"][0]["format"] = json!("F32P"),
                3 => mono_entry(&mut entries, 24)["info"]["props"]["object.serial"] = json!(249),
                4 => mono_entry(&mut entries, 11)["info"]["props"]["object.serial"] = json!(119),
                _ => mono_entry(&mut entries, 21)["info"]["params"]["Format"] = Value::Null,
            }
            let returned = graph_from(&entries);
            let reject = verify_pinned_graph_observation(&grant.source_fence, true, || {
                if returned.playback(42, 1000, 110)? != source
                    || returned.receiver(64, 1000, "isolated")? != dest {
                    return Err(denied("game audio route generation changed"));
                }
                returned.check_pinned_format_state(source, dest, format.as_ref(), links)
            });
            assert!(reject.is_err(), "fault {fault}");
            assert!(grant.source_fence.lost());
            assert!(grant.source_fence.readback_generation(true, || true).is_err());
            let late = evidence::sample_route(|| Ok(paused_at + 1), || Ok(()), || {
                graph_from(&good).check_active_format(source, dest, format.as_ref(), links)
            }).unwrap();
            assert!(evidence::monitor_active(grant, late, || Ok(paused_at + 2),
                || panic!("old admission must not drain"), || panic!("old admission must not reauthorize")).is_err());
            assert_eq!(grant.route_evidence.load(), 0);
        }
    }

    #[test]
    fn w53_rejoin_cutoff_uses_post_read_clock_only_for_the_proved_first_block() {
        let anchor = 3_995_000_000;
        let proof = proved_rejoin_block_fixture(1_100_000_000, anchor, anchor + 1, 0, true, true).unwrap();
        let deadline = proof.deadline_ns;
        for observed in [deadline - 1, deadline, deadline + 1] {
            let mut clock = SampleClock::after_drain(7, anchor).unwrap();
            assert!(matches!(clock.observe_read(7, anchor + 1, || Ok(PcmRead::Partial)).unwrap(),
                PcmRead::Partial));
            let PcmRead::Packet(mut bytes) = clock.observe_read(7, deadline - 1,
                || Ok(PcmRead::Packet(vec![1; CHUNK_BYTES]))).unwrap() else { panic!("full block") };
            let result = clock.finish_live_read(7, proof.generation, observed, Some(proof), &mut bytes);
            if observed < deadline {
                let packet = result.unwrap();
                assert!(proof.matches_first(packet.source_generation, packet.pts_ns, packet.end_ns().unwrap()));
                assert_eq!(packet.pcm.len(), CHUNK_BYTES);
                assert!(bytes.is_empty());
                assert!(!clock.first);
            } else {
                assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
                assert!(clock.retired && clock.first);
                assert_eq!(clock.next_pts_ns, anchor);
                assert_eq!(bytes, vec![0; CHUNK_BYTES]);
            }
        }
        // A normal first packet retains SampleClock's inclusive drift rule.
        let mut normal = SampleClock::after_drain(7, anchor).unwrap();
        let mut bytes = vec![1; CHUNK_BYTES];
        assert!(normal.finish_live_read(7, 0, deadline, None, &mut bytes).is_ok());
        for (generation, start) in [(0, anchor), (2, anchor), (1, anchor + 1)] {
            let mut other = SampleClock::after_drain(7, start).unwrap();
            let mut bytes = vec![1; CHUNK_BYTES];
            assert!(other.finish_live_read(7, generation, deadline - 1, Some(proof), &mut bytes).is_err());
            assert!(other.first && other.next_pts_ns == start);
            assert_eq!(bytes, vec![0; CHUNK_BYTES]);
        }
    }

    #[test]
    fn w53_rejoin_contention_keeps_the_eagain_prefix_cutoff() {
        let anchor = 3995_000_000;
        for (now, stalled) in [(4045_000_000, false), (4045_000_001, true)] {
            let mut clock = SampleClock::after_drain(7, anchor).unwrap();
            let mut chunks = PcmChunks::default();
            let mut half = &[0x5a; CHUNK_BYTES / 2][..];
            assert!(matches!(clock.observe_read(7, anchor+10_000_000, || chunks.read_from(&mut half)).unwrap(),
                PcmRead::Partial));
            let mut eagain = PipeSignal(io::ErrorKind::WouldBlock);
            let observed = clock.observe_read(7, now, || chunks.read_from(&mut eagain));
            if stalled {
                assert_eq!(observed.err().unwrap().kind(), io::ErrorKind::TimedOut);
                assert!(clock.retired);
            } else {
                assert!(matches!(observed, Ok(PcmRead::Empty(bytes)) if bytes == CHUNK_BYTES/2));
                assert!(!clock.retired);
            }
        }
    }

    #[test]
    fn w53_rejoin_poison_and_second_generation_are_not_temporary_contention() {
        let fence = PcmSourceFence::default();
        assert!(fence.pause(1100_000_000, true, Some(0), || true).unwrap());
        fence.resume(3995_000_000).unwrap();
        assert!(matches!(fence.sample_rejoin(0, 4008_000_000, || {
            assert!(fence.state.try_lock().is_ok(), "proof callback must not own the source lock");
            true
        }), RejoinSample::Proved(_)));
        assert!(fence.pause(4009_000_000, true, Some(1), || true).unwrap());
        fence.resume(4010_000_000).unwrap();
        let reader = fence.state.lock().unwrap();
        assert_eq!(fence.sample_rejoin(0, 4015_000_000, || true), RejoinSample::Unproved);
        drop(reader);
        assert_eq!(fence.sample_rejoin(0, 4015_000_000, || true), RejoinSample::Unproved);
        assert!(std::panic::catch_unwind(|| {
            let _guard = fence.state.lock().unwrap();
            panic!("synthetic poisoned source");
        }).is_err());
        assert_eq!(fence.sample_rejoin(1, 4015_000_000, || panic!("poison has no proof")),
            RejoinSample::Unproved, "the cached stamp cannot hide a poisoned source");
    }

    #[test]
    fn w53_proved_rejoin_window_stays_bound_to_one_fresh_same_source_anchor() {
        let ms=1_000_000;
        let pause=1100*ms;
        let anchor=3995*ms;
        let now=4008*ms;
        let fence=PcmSourceFence::default();
        assert!(fence.proved_rejoin_block(0,now,||true).is_none());
        assert!(fence.pause(pause,false,Some(0),||true).unwrap());
        assert!(fence.proved_rejoin_block(0,now,||true).is_none(),"unknown idle is not a resumed source");
        assert!(fence.resume(anchor).is_err());
        assert!(fence.pause(pause+ms,true,None,||true).unwrap());
        assert!(fence.proved_rejoin_block(0,now,||panic!("paused source does not read current proof")).is_none());
        // Re-observing the very same pause cannot defer its original limit.
        assert!(fence.pause(pause+200*ms,true,None,||true).unwrap());
        let expired_pause=PcmSourceFence::default();
        assert!(expired_pause.pause(pause,true,Some(0),||true).unwrap());
        assert!(expired_pause.pause(pause+200*ms,true,None,||true).unwrap());
        assert!(expired_pause.resume(pause+AUDIO_REJOIN_LIMIT_NS+1).is_err());
        fence.resume(anchor).unwrap();
        let proof=fence.proved_rejoin_block(0,now,||true).unwrap();
        assert_eq!((proof.generation,proof.anchor_ns,proof.end_ns,proof.deadline_ns),
            (1,anchor,4015*ms,4055*ms));
        assert_eq!(fence.proved_rejoin_block(0,4015*ms,||true),Some(proof));
        assert!(fence.proved_rejoin_block(1,4015*ms,||true).is_none(),"already completed generation cannot reopen");
        assert!(fence.proved_rejoin_block(0,4015*ms,||false).is_none(),"new source evidence unavailable");
        assert!(fence.resume(4016*ms).is_err(),"active episode is not a new anchor");
        assert_eq!(fence.proved_rejoin_block(0,4020*ms,||true),Some(proof));
        assert!(fence.submit_generation(0,true,||->io::Result<()>{panic!("late old block")}).is_err());
        assert!(fence.proved_rejoin_block(0,proof.deadline_ns,||true).is_none());
        assert!(fence.pause(4060*ms,true,Some(1),||true).unwrap());
        fence.resume(4061*ms).unwrap();
        assert!(fence.proved_rejoin_block(0,4062*ms,||true).is_none(),"a second episode cannot skip uncompleted first");
        fence.retire_observed_source_loss("fixture route lost");
        assert!(fence.proved_rejoin_block(1,4062*ms,||true).is_none());

        let stopped=PcmSourceFence::default();
        assert!(stopped.pause(pause,true,Some(0),||true).unwrap());
        stopped.resume(anchor).unwrap();
        stopped.retire(false);
        assert!(stopped.proved_rejoin_block(0,now,||panic!("Stop cannot borrow a live deadline")).is_none());
        stopped.retire_observed_source_loss("fixture hard loss");
        assert!(stopped.proved_rejoin_block(0,now,||true).is_none());
    }

    #[test]
    fn w52_pinned_graph_loss_overrides_ordinary_stop_without_reopening_pcm() {
        let mut entries = fixture();
        let graph = graph_from(&entries);
        let src = graph.playback(42, 1000, 110).unwrap();
        let dest = graph.receiver(64, 1000, "isolated").unwrap();
        let links = graph.check_links(src, dest, 2).unwrap().serials;
        let format = graph.source_format(src).unwrap();

        // A control with an unchanged graph may finish only an admitted
        // packet on ordinary Stop. A new write is never admitted.
        let ordinary = PcmSourceFence::default();
        ordinary.retire(false);
        assert!(verify_pinned_graph_observation(&ordinary, true, ||
            graph.check_pinned_format_state(src, dest, format.as_ref(), links)).unwrap());
        assert!(ordinary.submit_generation(0, true, || Ok(())).is_ok());
        assert!(ordinary.submit_generation(0, false, || Ok(())).is_err());

        // Teardown can remove a private link after Stop without a replacement.
        let mut teardown = entries.clone();
        teardown.remove(8);
        assert!(verify_pinned_graph_observation(&ordinary, true, ||
            graph_from(&teardown).check_pinned_format_state(src, dest, format.as_ref(), links)).is_err());
        assert!(ordinary.submit_generation(0, true, || Ok(())).is_ok());

        // Recycled link identity with the same ports and channel layout.
        entries[8]["info"]["props"]["object.serial"] = json!(999);
        let replacement = graph_from(&entries);
        for stop_first in [true, false] {
            let source = PcmSourceFence::default();
            if stop_first { source.retire(false); }
            assert!(verify_pinned_graph_observation(&source, true, ||
                replacement.check_pinned_format_state(src, dest, format.as_ref(), links)).is_err());
            if !stop_first { source.retire(false); }
            assert_eq!(source.observed_reason(), Some("game audio route generation changed"));
            assert!(source.lost());
            assert!(source.submit_generation(0, true, || -> io::Result<()> {
                panic!("a replaced graph must not drain any PCM")
            }).is_err());
            assert!(source.resume(1).is_err());
        }
    }

    #[test]
    fn w52_recording_pause_expiry_revoke_and_unknown_route_never_rearm() {
        let at=7_000_000_000;
        let proof=|at|evidence::sample_route(||Ok(at),||Ok(()),||Ok(())).unwrap();
        for lose in [false,true]{
            let receipt=RecordingAudioReceipt::confirm(&Scope(1,7,8,"test-output"),2,owner(),true,Arc::new(||true)).unwrap();
            let grant=&receipt.0;
            evidence::publish(grant,proof(at),||Ok(at)).unwrap();
            grant.source_fence.pause(at+1,true,Some(0),||grant.route_evidence.suspend(at+1)).unwrap();
            if lose {grant.source_fence.retire_observed_source_loss("game playback changed audio output");}
            else {receipt.revoke();}
            assert!(grant.source_fence.lost());
            assert!(grant.source_fence.resume(at+2).is_err());
            assert!(grant.source_fence.submit_generation(1,true,||->io::Result<()>{panic!("retired admission")}).is_err());
        }
        let fence=PcmSourceFence::default();
        fence.pause(at,true,None,||true).unwrap();
        assert!(!fence.can_resume(at+AUDIO_REJOIN_LIMIT_NS+1));
        assert!(fence.resume(at+AUDIO_REJOIN_LIMIT_NS+1).is_err());
        let expired=evidence::Published::default();
        expired.retire();
        assert!(!expired.suspend(at));
    }

    #[test]
    fn w52_capture_route_preserves_observed_mute_and_source_change_after_ordinary_stop() {
        use crate::bigpicture::system::audio_mixer::{AppAudioStream, PulseStreamReceipt};

        let initial = AppAudioStream {
            app_identity: Default::default(),
            stream_id: "91".into(),
            app_name: "fixture-game".into(),
            binary_name: "fixture".into(),
            app_id: Some(7),
            secure_pid: Some(42),
            pulse_receipt: Some(PulseStreamReceipt {
                sink: 99,
                serial: 110,
                game: Some(7),
                process_pid: None,
                secure_pid: Some(42),
                observed_gain: true,
                observed_mute: Some(false),
                track_owner: None,
            }),
            volume_pct: 100,
            muted: false,
        };
        let expected = exact_pulse_hint(std::slice::from_ref(&initial), 7, 42).unwrap();
        let mut muted = initial.clone();
        muted.pulse_receipt.as_mut().unwrap().observed_mute = Some(true);
        let mut unknown = initial.clone();
        unknown.pulse_receipt.as_mut().unwrap().observed_mute = None;
        unknown.muted = true; // Legacy display fallback does not prove actual mute.
        let mut headphones = initial.clone();
        headphones.pulse_receipt.as_mut().unwrap().sink = 100;
        let mut rejoined = initial.clone();
        rejoined.pulse_receipt.as_mut().unwrap().serial = 111;
        for (changed, fault) in [
            (vec![muted], PlaybackRouteFault::Muted),
            (vec![unknown], PlaybackRouteFault::MuteUnverified),
            (vec![headphones], PlaybackRouteFault::OutputChanged),
            (Vec::new(), PlaybackRouteFault::Unverified),
            (vec![rejoined], PlaybackRouteFault::IdentityChanged),
        ] {
            for stop_first in [false, true] {
                let receipt = RecordingAudioReceipt::confirm(
                    &Scope(1, 7, 8, "test-output"), 2, owner(), true, Arc::new(|| true),
                ).unwrap();
                let grant = &receipt.0;
                let stable = std::slice::from_ref(&initial);
                assert_eq!(observe_pulse_route(grant, stable, Some(expected), true).unwrap(), expected);
                let now = 5_000_000_000;
                let sample = evidence::sample_route(|| Ok(now), || Ok(()), || Ok(())).unwrap();
                evidence::publish(grant, sample, || Ok(now)).unwrap();

                if stop_first { receipt.revoke(); }
                let error = observe_pulse_route(grant, &changed, Some(expected), true).unwrap_err();
                if !stop_first { receipt.revoke(); }
                assert_eq!(error.to_string(), fault.reason());
                assert_eq!(grant.error().to_string(), fault.reason());
                assert!(grant.source_fence.lost());
                assert!(grant.route_evidence.is_retired());
                assert!(grant.source_fence.submit(true, || -> io::Result<()> {
                    panic!("a packet from the previously observed route must not reach the mux")
                }).is_err());
                let later = evidence::sample_route(|| Ok(now + 10), || Ok(()), || Ok(())).unwrap();
                assert!(evidence::publish(grant, later, || Ok(now + 10)).is_err());
            }
        }
    }

    #[test]
    fn w12_recording_audio_pulse_requires_one_observed_game_receipt_not_a_label() {
        use crate::bigpicture::system::audio_mixer::{
            AppAudioStream, PulseStreamReceipt, unique_game_playback_hint,
        };
        let mut stream = AppAudioStream {
            app_identity: Default::default(),
            stream_id: "91".into(),
            app_name: "fixture-game".into(),
            binary_name: "fixture".into(),
            app_id: Some(7),
            secure_pid: None,
            pulse_receipt: Some(PulseStreamReceipt {
                sink: 99,
                serial: 110,
                game: Some(7),
                process_pid: None,
                secure_pid: None,
                observed_gain: true,
                observed_mute: Some(false),
                track_owner: None,
            }),
            volume_pct: 100,
            muted: false,
        };
        let hint = unique_game_playback_hint(std::slice::from_ref(&stream), 7).unwrap();
        assert_eq!((hint.stream, hint.sink, hint.serial), (91, 99, 110));
        assert_eq!(stream.observed_pulse_mute(), Some(false));
        assert_eq!(exact_pulse_hint(std::slice::from_ref(&stream), 7, 42).unwrap(), hint);
        let mut foreign = stream.clone();
        foreign.secure_pid = Some(43);
        foreign.pulse_receipt.as_mut().unwrap().secure_pid = Some(43);
        assert!(exact_pulse_hint(&[foreign], 7, 42).is_err());
        let mut duplicate = stream.clone();
        duplicate.app_id = Some(8);
        duplicate.pulse_receipt.as_mut().unwrap().game = Some(8);
        assert!(exact_pulse_hint(&[stream.clone(), duplicate.clone()], 7, 42).is_err());
        duplicate.stream_id = "92".into();
        assert!(exact_pulse_hint(&[stream.clone(), duplicate], 7, 42).is_err());
        let mut unobserved_mute = stream.clone();
        unobserved_mute.pulse_receipt.as_mut().unwrap().observed_mute = None;
        assert_eq!(unobserved_mute.observed_pulse_mute(), None);
        assert!(exact_pulse_hint(&[unobserved_mute], 7, 42).is_err());
        let mut muted = stream.clone();
        muted.muted = true;
        muted.pulse_receipt.as_mut().unwrap().observed_mute = Some(true);
        assert!(exact_pulse_hint(&[muted], 7, 42).is_err());
        let mut unobserved_gain = stream.clone();
        unobserved_gain.pulse_receipt.as_mut().unwrap().observed_gain = false;
        assert!(unique_game_playback_hint(&[unobserved_gain], 7).is_none());
        let mut zero_serial = stream.clone();
        zero_serial.pulse_receipt.as_mut().unwrap().serial = 0;
        assert!(unique_game_playback_hint(&[zero_serial], 7).is_none());
        let mut contender = stream.clone();
        contender.pulse_receipt = None;
        contender.stream_id = "92".into();
        assert!(unique_game_playback_hint(&[stream.clone(), contender], 7).is_none());
        stream.pulse_receipt.as_mut().unwrap().game = None;
        assert!(unique_game_playback_hint(&[stream], 7).is_none());
    }

    // Pure admission and PCM fixtures; no helper, receiver, device or capture is opened.
    const M30Q_ORIGIN: u64 = 5_000_000_000;

    fn m30q_buffered_audio(scope: Arc<AtomicBool>)
        -> (RecordingAudioReceipt, Arc<ManualPcmFence>, SampleClock, PcmChunks)
    {
        buffered_audio_with_scope(Arc::new(move || scope.load(Ordering::Acquire)))
    }

    fn buffered_audio_with_scope(scope: Arc<dyn Fn() -> bool + Send + Sync>)
        -> (RecordingAudioReceipt, Arc<ManualPcmFence>, SampleClock, PcmChunks)
    {
        let gate = Arc::new(ManualPcmFence::default());
        let receipt = RecordingAudioReceipt::confirm_with_manual_fence(
            &Scope(1, 7, 8, "synthetic-output"), 2, owner(), true,
            scope, Some(gate.clone()),
        ).unwrap();
        let grant = &receipt.0;
        let sample = evidence::sample_route(|| Ok(M30Q_ORIGIN), || Ok(()), || Ok(())).unwrap();
        evidence::publish(grant, sample, || Ok(M30Q_ORIGIN)).unwrap();
        let mut clock = SampleClock::after_drain(grant.epoch, M30Q_ORIGIN).unwrap();
        let mut chunks = PcmChunks::for_layout(InputLayout::Stereo);
        let bytes = [0x53; FRAME_BYTES * 24];
        let mut src = bytes.as_slice();
        let read = gate.read_live(|| delivery::read_if_admitted(grant, || {
            clock.observe_read(grant.epoch, M30Q_ORIGIN + 1_000_000, || chunks.read_from(&mut src))
        })).unwrap();
        assert!(matches!(read, PcmRead::Partial));
        (receipt, gate, clock, chunks)
    }

    #[test]
    fn w53_m42l_stop_tail_revocation_at_commit_releases_source_and_discards_pcm() {
        use std::sync::{OnceLock, Weak, mpsc};
        use std::time::Duration;

        let (discarded, at_discard) = mpsc::channel();
        let (finished, completion) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let binding = Arc::new(OnceLock::<Weak<Admission>>::new());
            let original = binding.clone();
            let allowed = Arc::new(AtomicBool::new(true));
            let scope = allowed.clone();
            let (receipt, gate, mut clock, mut chunks) = buffered_audio_with_scope(Arc::new(move || {
                // Arm only after the synthetic prefix has been read. Withdraw
                // exactly at the mutex-protected claim, not during verify_with.
                if let Some(grant) = original.get().and_then(Weak::upgrade)
                    && matches!(grant.source_fence.state.try_lock(), Err(std::sync::TryLockError::WouldBlock))
                {
                    scope.store(false, Ordering::Release);
                }
                scope.load(Ordering::Acquire)
            }));
            let grant = &receipt.0;
            assert!(binding.set(Arc::downgrade(grant)).is_ok());
            let now = Instant::now();
            assert!(gate.begin_tail(now, now + Duration::from_secs(2)));
            let mut first_discard = Some(discarded);
            let result = delivery::finish_stop_tail(
                grant, 0, &mut clock, || Ok(()), || Ok(M30Q_ORIGIN + 2_000_000),
                |admit| {
                    assert!(!admit, "revoked PCM reached the save path");
                    chunks.clear();
                    if let Some(signal) = first_discard.take() { signal.send(()).unwrap(); }
                    Ok(None)
                },
            );
            assert!(!allowed.load(Ordering::Acquire), "withdrawal must reach the protected claim");
            assert_eq!(result.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
            assert!(clock.retired && chunks.0.is_empty() && grant.route_evidence.is_retired());
            assert!(grant.source_fence.state.try_lock().is_ok(), "stop did not release the source");
            receipt.revoke();
            finished.send(()).unwrap();
        });
        at_discard.recv().expect("stop must discard its real buffered prefix");
        completion.recv_timeout(Duration::from_secs(2))
            .expect("authorization rejection deadlocked the stop/save path");
        worker.join().unwrap();
    }

    #[test]
    fn w53_m30q_monitor_stop_tail_cancellation_preserves_pre_fence_pcm() {
        let (receipt, gate, mut clock, mut chunks) = m30q_buffered_audio(Arc::new(AtomicBool::new(true)));
        let grant = &receipt.0;
        let now = Instant::now();
        let until = now + std::time::Duration::from_secs(2);
        assert!(poll_route_probe(grant, now, until, Ok(None::<()>)).unwrap().is_none());
        let result = evidence::sample_route(
            || Ok(M30Q_ORIGIN + 2_000_000),
            || {
                assert!(gate.begin_tail(now, until));
                poll_route_probe(grant, now, until, Ok(None::<()>)).map(|_| ())
            },
            || panic!("must not start the next probe after live cancellation"),
        );
        let error = result.err().expect("in-flight probe must yield to explicit Stop");
        assert!(error.get_ref().is_some_and(|cause| cause.is::<ManualLiveReadFenced>()));
        grant.handle_monitor_error(&error);
        assert!(!grant.current(grant.epoch) && grant.stop_tail_current());
        assert!(!grant.source_fence.lost());
        assert_eq!(grant.route_evidence.load(), M30Q_ORIGIN);
        assert!(gate.read_live::<()>(|| panic!("no post-fence PCM")).is_err());

        // Even a result completed immediately before Stop cannot renew evidence afterward.
        let late = evidence::sample_route(|| Ok(M30Q_ORIGIN + 1), || Ok(()), || Ok(())).unwrap();
        assert!(evidence::publish(grant, late, || Ok(M30Q_ORIGIN + 1)).is_err());
        assert_eq!(grant.route_evidence.load(), M30Q_ORIGIN);
        let mut finish = || delivery::finish_stop_tail(
            grant, 0, &mut clock, || Ok(()), || Ok(M30Q_ORIGIN + 2_000_000),
            |admit| if admit { Ok(chunks.take_stop_tail()) } else { chunks.clear(); Ok(None) },
        );
        assert_eq!(finish().unwrap().unwrap().pcm, [0x53; FRAME_BYTES * 24]);
        assert!(finish().is_err(), "no second tail");
        assert!(chunks.0.is_empty());
    }

    #[test]
    fn w53_m30q_monitor_real_route_or_timeout_fault_still_aborts_stop_tail() {
        for fault in ["deadline", "source", "owner", "wake", "scope", "expired", "io", "exit"] {
            let scope = Arc::new(AtomicBool::new(true));
            let (receipt, gate, mut clock, mut chunks) = m30q_buffered_audio(scope.clone());
            let grant = &receipt.0;
            let now = Instant::now();
            let until = now + std::time::Duration::from_secs(2);
            // An already expired logical clock interval, without wall-clock sleeps.
            let (start, end) = if fault == "expired" {
                (now - std::time::Duration::from_millis(1), now)
            } else { (now, until) };
            assert!(gate.begin_tail(start, end));
            let cancelled = || poll_route_probe(grant, now, until, Ok(None::<()>)).unwrap_err();
            let error = match fault {
                "deadline" => {
                    let e = poll_route_probe(grant, until, until, Ok(None::<()>)).unwrap_err();
                    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
                    e
                }
                "source" => {
                    let e = cancelled();
                    grant.source_fence.retire_observed_source_loss("synthetic pinned route changed");
                    e
                }
                "scope" => {
                    let e = cancelled();
                    scope.store(false, Ordering::Release);
                    e
                }
                "expired" => cancelled(),
                "owner" => denied("managed game process generation changed"),
                "wake" => denied("game audio crossed suspend or wake generation"),
                "exit" => {
                    assert_eq!(poll_route_probe(grant, now, until, Ok(Some(false))).unwrap(), Some(false));
                    invalid("local audio graph tool failed")
                }
                _ => poll_route_probe::<()>(grant, now, until, Err(io::ErrorKind::Interrupted.into()))
                    .unwrap_err(), // A real EINTR is not proof of a manual fence.
            };
            grant.handle_monitor_error(&error);
            assert!(grant.stopped.load(Ordering::Acquire), "{fault}");
            assert!(grant.route_evidence.is_retired() && !grant.stop_tail_current(), "{fault}");
            let result = delivery::finish_stop_tail(
                grant, 0, &mut clock, || Ok(()), || Ok(M30Q_ORIGIN + 2_000_000),
                |admit| {
                    assert!(!admit, "{fault}: a hard fault must never drain PCM");
                    chunks.clear();
                    Ok(None)
                },
            );
            assert!(result.is_err() && chunks.0.is_empty(), "{fault}");
        }
    }

    #[test]
    fn m27u_explicit_tail_gate_preserves_only_pre_fence_buffer_and_current_route(){
        let gate=Arc::new(ManualPcmFence::default());
        let start=Instant::now();
        let owner=GamePlaybackOwner::new(42,678,"/synthetic/game".to_owned()).unwrap();
        let receipt=RecordingAudioReceipt::confirm_with_manual_fence(&Scope(1,7,8,"synthetic-output"),
            2,owner,true,Arc::new(||true),Some(gate.clone())).unwrap();
        let grant=&receipt.0;
        let origin=5_000_000_000;
        let evidence=evidence::sample_route(||Ok(origin),||Ok(()),||Ok(())).unwrap();
        evidence::publish(grant,evidence,||Ok(origin)).unwrap();
        let mut clock=SampleClock::after_drain(2,origin).unwrap();
        let raw=vec![7u8;FRAME_BYTES*24];
        let mut chunks=PcmChunks::for_layout(InputLayout::Stereo);
        let mut input=raw.as_slice();
        assert!(matches!(gate.read_live(||delivery::read_if_admitted(grant,||
            clock.observe_read(2,origin+1_000_000,||chunks.read_from(&mut input)))).unwrap(),PcmRead::Partial));
        assert!(gate.begin_tail(start,start+std::time::Duration::from_millis(500)));
        assert!(!grant.current(2)&&grant.stop_tail_current());
        assert!(gate.read_live::<()>(||panic!("post-fence read")).is_err());
        assert!(!gate.begin_tail(start,start+std::time::Duration::from_secs(10)));
        let tail=delivery::finish_stop_tail(grant,0,&mut clock,||Ok(()),||Ok(origin+2_000_000),
            |admit|if admit{Ok(chunks.take_stop_tail())}else{chunks.clear();Ok(None)}).unwrap().unwrap();
        assert_eq!(tail.pcm,raw);
        assert!(chunks.0.is_empty());
        assert!(grant.source_fence.submit_generation(0,true,||gate.write_tail(||Ok(()))).is_ok());
        assert!(grant.source_fence.submit_generation(0,false,||Ok(())).is_err());
        gate.retire();
        assert!(!grant.stop_tail_current());
        assert!(gate.write_tail::<()>(||panic!("retired tail cannot write")).is_err());
    }

    #[test]
    fn w52_m27l_ordinary_stop_flushes_aligned_partial_tail_across_thirty_seconds() {
        let synth_raw = |layout: InputLayout, frames: usize, seed: u32, trailing: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(frames * layout.frame_bytes() + trailing.len());
            for frame in 0..frames {
                let left = (frame as u32)
                    .wrapping_mul(73)
                    .wrapping_add(seed.wrapping_mul(97))
                    .wrapping_add(1) as i16;
                out.extend_from_slice(&left.to_le_bytes());
                if layout == InputLayout::Stereo {
                    let right = left.wrapping_neg().wrapping_sub(3);
                    out.extend_from_slice(&right.to_le_bytes());
                }
            }
            out.extend_from_slice(trailing);
            out
        };
        let expected_stereo = |layout: InputLayout, raw: &[u8], frames: usize| -> Vec<u8> {
            let mut stereo = Vec::with_capacity(frames * FRAME_BYTES);
            match layout {
                InputLayout::Stereo => stereo.extend_from_slice(&raw[..frames * FRAME_BYTES]),
                InputLayout::Mono => {
                    for sample in raw[..frames * 2].chunks_exact(2) {
                        stereo.extend_from_slice(sample);
                        stereo.extend_from_slice(sample);
                    }
                }
            }
            stereo
        };
        let run_full_blocks = |grant: &Admission,
                               layout: InputLayout,
                               clock: &mut SampleClock,
                               chunks: &mut PcmChunks,
                               start_ns: u64,
                               blocks: usize,
                               generation: u64|
         -> u64 {
            let mut pts = start_ns;
            let mut last_proof = start_ns;
            for block in 0..blocks {
                if pts - last_proof >= 400_000_000 {
                    let sample = evidence::sample_route(|| Ok(pts), || Ok(()), || Ok(())).unwrap();
                    evidence::publish(grant, sample, || Ok(pts)).unwrap();
                    last_proof = pts;
                }
                let raw = synth_raw(layout, 960, (block as u32) + (generation as u32 * 5000), &[]);
                let cut = if layout == InputLayout::Mono {
                    if block % 2 == 0 { 19 } else { 1451 }
                } else if block < 750 {
                    17
                } else {
                    1023
                };
                assert!(matches!(
                    delivery::read_if_admitted(grant, || {
                        clock.observe_read(2, pts + 1, || chunks.read_from(&mut &raw[..cut]))
                    })
                    .unwrap(),
                    PcmRead::Partial
                ));
                assert!(matches!(
                    delivery::read_if_admitted(grant, || {
                        clock.observe_read(2, pts + 2, || {
                            chunks.read_from(&mut PipeSignal(io::ErrorKind::Interrupted))
                        })
                    })
                    .unwrap(),
                    PcmRead::Interrupted
                ));
                let PcmRead::Empty(buffered) = delivery::read_if_admitted(grant, || {
                    clock.observe_read(2, pts + 10_000_000, || {
                        chunks.read_from(&mut PipeSignal(io::ErrorKind::WouldBlock))
                    })
                })
                .unwrap() else {
                    panic!("incomplete block must not be emitted");
                };
                assert_eq!(buffered, layout.buffered_stereo_bytes(cut));
                let now = pts + 20_000_000;
                let PcmRead::Packet(pcm) = delivery::read_if_admitted(grant, || {
                    clock.observe_read(2, now, || chunks.read_from(&mut &raw[cut..]))
                })
                .unwrap() else {
                    panic!("complete block must be emitted");
                };
                assert_eq!(pcm, expected_stereo(layout, &raw, 960));
                let packet = clock.packet(2, now, pcm).unwrap();
                assert_eq!(packet.pts_ns, pts);
                pts = packet.end_ns().unwrap();
            }
            let sample = evidence::sample_route(|| Ok(pts), || Ok(()), || Ok(())).unwrap();
            evidence::publish(grant, sample, || Ok(pts)).unwrap();
            pts
        };

        let origin = 9_000_000_000;
        for layout in [InputLayout::Stereo, InputLayout::Mono] {
            let trailing: &[u8] = match layout {
                InputLayout::Stereo => &[0xee, 0xdd, 0xcc],
                InputLayout::Mono => &[0xee],
            };
            for (full_blocks, tail_frames) in [(1499usize, 959usize), (1500, 1), (1500, 17), (1500, 480)] {
                let receipt = RecordingAudioReceipt::confirm(
                    &Scope(1, 7, 8, "test-output"),
                    2,
                    owner(),
                    true,
                    Arc::new(|| true),
                )
                .unwrap();
                let grant = &receipt.0;
                let initial = evidence::sample_route(|| Ok(origin), || Ok(()), || Ok(())).unwrap();
                evidence::publish(grant, initial, || Ok(origin)).unwrap();
                let mut clock = SampleClock::after_drain(2, origin).unwrap();
                let mut chunks = PcmChunks::for_layout(layout);

                let last_full_end = run_full_blocks(grant, layout, &mut clock, &mut chunks, origin, full_blocks, 0);
                let tail_raw = synth_raw(layout, tail_frames, 90_001, trailing);
                let split = tail_raw.len() / 2;
                if split > 0 {
                    assert!(matches!(
                        delivery::read_if_admitted(grant, || {
                            clock.observe_read(2, last_full_end + 1_000_000, || {
                                chunks.read_from(&mut &tail_raw[..split])
                            })
                        })
                        .unwrap(),
                        PcmRead::Partial
                    ));
                }
                assert!(matches!(
                    delivery::read_if_admitted(grant, || {
                        clock.observe_read(2, last_full_end + 2_000_000, || {
                            chunks.read_from(&mut &tail_raw[split..])
                        })
                    })
                    .unwrap(),
                    PcmRead::Partial
                ));
                let PcmRead::Empty(buffered) = delivery::read_if_admitted(grant, || {
                    clock.observe_read(2, last_full_end + 3_000_000, || {
                        chunks.read_from(&mut PipeSignal(io::ErrorKind::WouldBlock))
                    })
                })
                .unwrap() else {
                    panic!("partial tail stays buffered until ordinary stop");
                };
                assert_eq!(buffered, layout.buffered_stereo_bytes(tail_raw.len()));

                let expected_tail_ns = pcm_frames_ns(tail_frames).unwrap();
                let stop_now = last_full_end + expected_tail_ns.max(3_000_000) + 1_000_000;
                let tail = delivery::finish_stop_tail(
                    grant,
                    0,
                    &mut clock,
                    || Ok(()),
                    || Ok(stop_now),
                    |admit| {
                        if admit {
                            Ok(chunks.take_stop_tail())
                        } else {
                            chunks.clear();
                            Ok(None)
                        }
                    },
                )
                .unwrap()
                .expect("ordinary stop must not swallow buffered valid frames");

                assert_eq!(tail.epoch, 2);
                assert_eq!(tail.source_generation, 0);
                assert_eq!(tail.pts_ns, last_full_end);
                assert_eq!(tail.pcm.len(), tail_frames * FRAME_BYTES);
                assert!(tail.pcm.len() < CHUNK_BYTES);
                assert_eq!(tail.pcm, expected_stereo(layout, &tail_raw, tail_frames));
                let total_frames = full_blocks * 960 + tail_frames;
                assert_eq!(
                    tail.end_ns(),
                    Some(origin + pcm_frames_ns(total_frames).unwrap()),
                    "layout={layout:?} full={full_blocks} tail={tail_frames}"
                );
                assert!(chunks.0.is_empty());
                assert!(clock.retired);
                assert!(clock.packet(2, stop_now + 20_000_000, vec![0; CHUNK_BYTES]).is_err());
                assert!(clock.finish_tail(2, stop_now + 1_000_000, vec![1; FRAME_BYTES]).is_err());
                assert!(!grant.source_fence.lost());
                assert!(grant.source_fence.submit_generation(0, true, || Ok(())).is_ok());
                assert!(grant.source_fence.submit_generation(0, false, || Ok(())).is_err());
                assert_eq!(grant.source_fence.readback_generation(true, || false), Ok(Some(0)));
                assert_eq!(grant.source_fence.readback_generation(false, || true), Ok(None));
                assert!(
                    delivery::finish_stop_tail(
                        grant,
                        0,
                        &mut clock,
                        || Ok(()),
                        || Ok(stop_now + 1),
                        |admit| {
                            assert!(!admit, "second stop flush must never admit");
                            chunks.clear();
                            Ok(None)
                        },
                    )
                    .is_err()
                );
            }

            // Sub-frame leftover bytes or an empty boundary across 30s must not
            // fabricate silence or fail an ordinary stop.
            for sub_frame_len in 0..layout.frame_bytes() {
                let receipt = RecordingAudioReceipt::confirm(
                    &Scope(1, 7, 8, "test-output"),
                    2,
                    owner(),
                    true,
                    Arc::new(|| true),
                )
                .unwrap();
                let grant = &receipt.0;
                let initial = evidence::sample_route(|| Ok(origin), || Ok(()), || Ok(())).unwrap();
                evidence::publish(grant, initial, || Ok(origin)).unwrap();
                let mut clock = SampleClock::after_drain(2, origin).unwrap();
                let mut chunks = PcmChunks::for_layout(layout);
                let at_30s = run_full_blocks(grant, layout, &mut clock, &mut chunks, origin, 1500, 0);
                assert_eq!(at_30s - origin, 30_000_000_000);
                if sub_frame_len > 0 {
                    let junk = vec![0x7a; sub_frame_len];
                    assert!(matches!(
                        delivery::read_if_admitted(grant, || {
                            clock.observe_read(2, at_30s + 1_000_000, || chunks.read_from(&mut junk.as_slice()))
                        })
                        .unwrap(),
                        PcmRead::Partial
                    ));
                }
                let stop_now = at_30s + 2_000_000;
                let result = delivery::finish_stop_tail(
                    grant,
                    0,
                    &mut clock,
                    || Ok(()),
                    || Ok(stop_now),
                    |admit| {
                        if admit {
                            Ok(chunks.take_stop_tail())
                        } else {
                            chunks.clear();
                            Ok(None)
                        }
                    },
                )
                .unwrap();
                assert!(result.is_none(), "sub-frame bytes must not emit silence");
                assert!(chunks.0.is_empty());
                assert!(clock.retired);
                assert!(!grant.source_fence.lost());
                assert_eq!(grant.source_fence.readback_generation(true, || false), Ok(Some(0)));
            }

            // A verified pause/rejoin episode crossing 30s binds the stop tail
            // strictly to the rejoined generation; old generation 0 cannot flush.
            let receipt = RecordingAudioReceipt::confirm(
                &Scope(1, 7, 8, "test-output"),
                2,
                owner(),
                true,
                Arc::new(|| true),
            )
            .unwrap();
            let grant = &receipt.0;
            let initial = evidence::sample_route(|| Ok(origin), || Ok(()), || Ok(())).unwrap();
            evidence::publish(grant, initial, || Ok(origin)).unwrap();
            let mut gen0_clock = SampleClock::after_drain(2, origin).unwrap();
            let mut chunks = PcmChunks::for_layout(layout);
            let before_pause = run_full_blocks(grant, layout, &mut gen0_clock, &mut chunks, origin, 750, 0);
            let pause_at = before_pause + 10_000_000;
            assert!(
                grant
                    .source_fence
                    .pause(pause_at, true, Some(0), || grant.route_evidence.suspend(pause_at))
                    .unwrap()
            );
            let anchor = pause_at + 400_000_000;
            let rejoined_proof = evidence::sample_route(|| Ok(anchor), || Ok(()), || Ok(())).unwrap();
            evidence::publish(grant, rejoined_proof, || Ok(anchor)).unwrap();
            grant.source_fence.resume(anchor).unwrap();
            let mut gen1_clock = SampleClock::after_drain(2, anchor).unwrap();
            let at_rejoined_30s =
                run_full_blocks(grant, layout, &mut gen1_clock, &mut chunks, anchor, 1500, 1);
            let tail_raw = synth_raw(layout, 333, 42_000, trailing);
            assert!(matches!(
                delivery::read_if_admitted(grant, || {
                    gen1_clock.observe_read(2, at_rejoined_30s + 2_000_000, || {
                        chunks.read_from(&mut tail_raw.as_slice())
                    })
                })
                .unwrap(),
                PcmRead::Partial
            ));
            let stop_now = at_rejoined_30s + pcm_frames_ns(333).unwrap() + 1_000_000;
            let mut stale_chunks = PcmChunks::for_layout(layout);
            stale_chunks.0.extend_from_slice(&tail_raw);
            assert!(
                delivery::finish_stop_tail(
                    grant,
                    0,
                    &mut gen0_clock,
                    || Ok(()),
                    || Ok(stop_now),
                    |admit| {
                        assert!(!admit, "stale generation must not take live episode tail");
                        stale_chunks.clear();
                        Ok(None)
                    },
                )
                .is_err()
            );
            assert!(stale_chunks.0.is_empty());
            let tail = delivery::finish_stop_tail(
                grant,
                1,
                &mut gen1_clock,
                || Ok(()),
                || Ok(stop_now),
                |admit| {
                    if admit {
                        Ok(chunks.take_stop_tail())
                    } else {
                        chunks.clear();
                        Ok(None)
                    }
                },
            )
            .unwrap()
            .expect("rejoined episode flushes aligned partial tail");
            assert_eq!(tail.source_generation, 1);
            assert_eq!(tail.pts_ns, at_rejoined_30s);
            assert_eq!(tail.pcm, expected_stereo(layout, &tail_raw, 333));
            assert_eq!(
                tail.end_ns(),
                Some(anchor + pcm_frames_ns(1500 * 960 + 333).unwrap())
            );
            assert!(grant.source_fence.submit_generation(0, true, || Ok(())).is_err());
            assert!(grant.source_fence.submit_generation(1, true, || Ok(())).is_ok());
        }
    }

    #[test]
    fn w52_m27l_route_loss_mute_and_revocation_never_drain_partial_stop_tail() {
        use crate::bigpicture::system::audio_mixer::{AppAudioStream, PulseStreamReceipt};

        const START: u64 = 9_000_000_000;
        let base_stream = AppAudioStream {
            app_identity: Default::default(),
            stream_id: "91".into(),
            app_name: "fixture-game".into(),
            binary_name: "fixture".into(),
            app_id: Some(7),
            secure_pid: Some(42),
            pulse_receipt: Some(PulseStreamReceipt {
                sink: 99,
                serial: 110,
                game: Some(7),
                process_pid: None,
                secure_pid: Some(42),
                observed_gain: true,
                observed_mute: Some(false),
                track_owner: None,
            }),
            volume_pct: 100,
            muted: false,
        };
        let expected_hint = exact_pulse_hint(std::slice::from_ref(&base_stream), 7, 42).unwrap();

        let faults = [
            "muted",
            "mute_unverified",
            "output_changed",
            "stream_missing",
            "identity_changed",
            "graph_replaced",
            "revoked",
            "scope_revoked",
            "scope_raced_clock",
            "owner_reused",
            "receiver_dead",
            "paused",
            "evidence_expired",
            "wake_crossed",
            "clock_stale",
            "clock_rollback",
            "future_pts",
            "empty_clock_stalled",
        ];

        for layout in [InputLayout::Stereo, InputLayout::Mono] {
            let partial_bytes: Vec<u8> = match layout {
                InputLayout::Stereo => (0..480 * 4 + 3).map(|i| ((i % 251) + 1) as u8).collect(),
                InputLayout::Mono => (0..480 * 2 + 1).map(|i| ((i % 251) + 1) as u8).collect(),
            };
            for fault in faults {
                let live = Arc::new(AtomicBool::new(true));
                let observed = live.clone();
                let receipt = RecordingAudioReceipt::confirm(
                    &Scope(1, 7, 8, "test-output"),
                    2,
                    owner(),
                    true,
                    Arc::new(move || observed.load(Ordering::Acquire)),
                )
                .unwrap();
                let grant = &receipt.0;
                let sample = evidence::sample_route(|| Ok(START), || Ok(()), || Ok(())).unwrap();
                evidence::publish(grant, sample, || Ok(START)).unwrap();

                let mut clock = SampleClock::after_drain(2, START).unwrap();
                let mut chunks = PcmChunks::for_layout(layout);
                // Advance one complete block so steady-state drift rules apply.
                let full_raw = vec![0x23u8; layout.chunk_bytes()];
                let PcmRead::Packet(first_pcm) = delivery::read_if_admitted(grant, || {
                    clock.observe_read(2, START + 20_000_000, || chunks.read_from(&mut full_raw.as_slice()))
                })
                .unwrap() else {
                    panic!("initial full block");
                };
                let first = clock.packet(2, START + 20_000_000, first_pcm).unwrap();
                let after_first = first.end_ns().unwrap();
                assert_eq!(after_first, START + 20_000_000);

                if fault != "empty_clock_stalled" {
                    assert!(matches!(
                        delivery::read_if_admitted(grant, || {
                            clock.observe_read(2, after_first + 10_000_000, || {
                                chunks.read_from(&mut partial_bytes.as_slice())
                            })
                        })
                        .unwrap(),
                        PcmRead::Partial
                    ));
                    assert!(!chunks.0.is_empty());
                }

                let mut stop_now = after_first + 12_000_000;
                let mut expect_lost = true;
                match fault {
                    "muted" => {
                        let mut changed = base_stream.clone();
                        changed.pulse_receipt.as_mut().unwrap().observed_mute = Some(true);
                        assert!(observe_pulse_route(grant, &[changed], Some(expected_hint), true).is_err());
                    }
                    "mute_unverified" => {
                        let mut changed = base_stream.clone();
                        changed.pulse_receipt.as_mut().unwrap().observed_mute = None;
                        assert!(observe_pulse_route(grant, &[changed], Some(expected_hint), true).is_err());
                    }
                    "output_changed" => {
                        let mut changed = base_stream.clone();
                        changed.pulse_receipt.as_mut().unwrap().sink = 100;
                        assert!(observe_pulse_route(grant, &[changed], Some(expected_hint), true).is_err());
                    }
                    "stream_missing" => {
                        assert!(observe_pulse_route(grant, &[], Some(expected_hint), true).is_err());
                    }
                    "identity_changed" => {
                        let mut changed = base_stream.clone();
                        changed.pulse_receipt.as_mut().unwrap().serial = 111;
                        assert!(observe_pulse_route(grant, &[changed], Some(expected_hint), true).is_err());
                    }
                    "graph_replaced" => {
                        let mut entries = match layout {
                            InputLayout::Stereo => fixture(),
                            InputLayout::Mono => mono_graph_fixture(),
                        };
                        let g = graph_from(&entries);
                        let src = g.playback(42, 1000, 110).unwrap();
                        let dst = g.receiver(64, 1000, "isolated").unwrap();
                        let fmt = g.source_format(src).unwrap();
                        let links = g.check_links(src, dst, layout.channels()).unwrap().serials;
                        mono_entry(&mut entries, 24)["info"]["props"]["object.serial"] = json!(999);
                        assert!(
                            verify_pinned_graph_observation(&grant.source_fence, true, || {
                                graph_from(&entries).check_pinned_format_state(src, dst, fmt.as_ref(), links)
                            })
                            .is_err()
                        );
                    }
                    "revoked" => {
                        receipt.revoke();
                        expect_lost = false;
                    }
                    "scope_revoked" => {
                        live.store(false, Ordering::Release);
                        expect_lost = false;
                    }
                    "scope_raced_clock" => {
                        expect_lost = false;
                    }
                    "paused" => {
                        assert!(
                            grant
                                .source_fence
                                .pause(after_first + 11_000_000, true, Some(0), || {
                                    grant.route_evidence.suspend(after_first + 11_000_000)
                                })
                                .unwrap()
                        );
                    }
                    "evidence_expired" => {
                        stop_now = START + 650_000_001;
                    }
                    "clock_stale" => {
                        stop_now = after_first + 10_000_000 + MAX_CLOCK_DRIFT_NS + 1;
                    }
                    "clock_rollback" => {
                        stop_now = after_first + 9_999_999;
                    }
                    "future_pts" => {
                        // Seed a clock whose next_pts_ns is still ahead of now.
                        let mut early_clock = SampleClock::after_drain(2, START).unwrap();
                        let early_pcm = early_clock
                            .packet(2, START + 15_000_000, vec![0x11; CHUNK_BYTES])
                            .unwrap();
                        assert_eq!(early_pcm.end_ns(), Some(START + 20_000_000));
                        clock = early_clock;
                        stop_now = START + 18_000_000;
                    }
                    "empty_clock_stalled" => {
                        stop_now = after_first + MAX_CLOCK_DRIFT_NS + 1;
                    }
                    _ => {}
                }

                let err = delivery::finish_stop_tail(
                    grant,
                    0,
                    &mut clock,
                    || match fault {
                        "owner_reused" => grant
                            .owner
                            .verify_observed(|| Some(679), || Ok("0::/user.slice/synthetic-game.scope".into())),
                        "receiver_dead" => Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "isolated game audio receiver disappeared",
                        )),
                        _ => Ok(()),
                    },
                    || match fault {
                        "scope_raced_clock" => {
                            live.store(false, Ordering::Release);
                            Ok(stop_now)
                        }
                        "wake_crossed" => Err(denied("game audio crossed suspend or wake generation")),
                        _ => Ok(stop_now),
                    },
                    |admit| {
                        if admit {
                            Ok(chunks.take_stop_tail())
                        } else {
                            chunks.clear();
                            Ok(None)
                        }
                    },
                )
                .err()
                .expect(fault);

                assert!(!err.to_string().is_empty(), "layout={layout:?} fault={fault}");
                assert!(chunks.0.is_empty(), "buffered tail not scrubbed for {layout:?}/{fault}");
                assert!(clock.retired, "clock not retired for {layout:?}/{fault}");
                assert!(grant.route_evidence.is_retired(), "evidence not retired for {layout:?}/{fault}");
                assert_eq!(
                    grant.source_fence.lost(),
                    expect_lost,
                    "unexpected fence loss state for {layout:?}/{fault}"
                );
                if expect_lost {
                    assert!(
                        grant
                            .source_fence
                            .submit_generation(0, true, || -> io::Result<()> {
                                panic!("lost/muted source {fault} must not submit old PCM")
                            })
                            .is_err()
                    );
                }
            }

            // Even after an ordinary stop cleanly takes the partial tail, a
            // late observed mute or route replacement overrides Stopped and
            // blocks submission of that tail block to the muxer.
            for late_fault in ["muted", "output_changed", "graph_replaced"] {
                let receipt = RecordingAudioReceipt::confirm(
                    &Scope(1, 7, 8, "test-output"),
                    2,
                    owner(),
                    true,
                    Arc::new(|| true),
                )
                .unwrap();
                let grant = &receipt.0;
                let sample = evidence::sample_route(|| Ok(START), || Ok(()), || Ok(())).unwrap();
                evidence::publish(grant, sample, || Ok(START)).unwrap();
                let mut clock = SampleClock::after_drain(2, START).unwrap();
                let mut chunks = PcmChunks::for_layout(layout);
                assert!(matches!(
                    delivery::read_if_admitted(grant, || {
                        clock.observe_read(2, START + 10_000_000, || {
                            chunks.read_from(&mut partial_bytes.as_slice())
                        })
                    })
                    .unwrap(),
                    PcmRead::Partial
                ));
                let tail = delivery::finish_stop_tail(
                    grant,
                    0,
                    &mut clock,
                    || Ok(()),
                    || Ok(START + 11_000_000),
                    |admit| {
                        if admit {
                            Ok(chunks.take_stop_tail())
                        } else {
                            chunks.clear();
                            Ok(None)
                        }
                    },
                )
                .unwrap()
                .expect("ordinary stop tail");
                assert_eq!(tail.pcm.len(), 480 * FRAME_BYTES);

                let expected_reason = match late_fault {
                    "muted" => {
                        let mut changed = base_stream.clone();
                        changed.pulse_receipt.as_mut().unwrap().observed_mute = Some(true);
                        assert!(observe_pulse_route(grant, &[changed], Some(expected_hint), true).is_err());
                        "game playback is muted"
                    }
                    "output_changed" => {
                        let mut changed = base_stream.clone();
                        changed.pulse_receipt.as_mut().unwrap().sink = 100;
                        assert!(observe_pulse_route(grant, &[changed], Some(expected_hint), true).is_err());
                        "game playback changed audio output"
                    }
                    _ => {
                        let mut entries = match layout {
                            InputLayout::Stereo => fixture(),
                            InputLayout::Mono => mono_graph_fixture(),
                        };
                        let g = graph_from(&entries);
                        let src = g.playback(42, 1000, 110).unwrap();
                        let dst = g.receiver(64, 1000, "isolated").unwrap();
                        let fmt = g.source_format(src).unwrap();
                        let links = g.check_links(src, dst, layout.channels()).unwrap().serials;
                        mono_entry(&mut entries, 24)["info"]["props"]["object.serial"] = json!(999);
                        assert!(
                            verify_pinned_graph_observation(&grant.source_fence, true, || {
                                graph_from(&entries).check_pinned_format_state(src, dst, fmt.as_ref(), links)
                            })
                            .is_err()
                        );
                        "game audio route generation changed"
                    }
                };
                assert!(grant.source_fence.lost());
                assert_eq!(grant.source_fence.observed_reason(), Some(expected_reason));
                assert_eq!(
                    grant.source_fence.readback_generation(true, || false),
                    Err(expected_reason)
                );
                assert!(
                    grant
                        .source_fence
                        .submit_generation(tail.source_generation, true, || -> io::Result<()> {
                            panic!("late {late_fault} must block tail submission")
                        })
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn m51a_stereo_route_generation_cannot_alias_unrelated_objects_and_no_track_never_falls_back() {
        let entries = fixture();
        let g = graph_from(&entries);
        let source = g.playback(42, 1000, 110).unwrap();
        let dest = g.receiver(64, 1000, "isolated").unwrap();
        let links = g.check_links(source, dest, 2).unwrap().serials;
        let format = g.source_format(source).unwrap();
        g.check_active_format(source, dest, format.as_ref(), links).unwrap();

        // The graph must prove distinct endpoint/client/port and link generations
        // even when no object IDs or endpoint labels changed.
        for serial in [100, 110, 120, 130, 200, 210, 220, 230, 240, 250] {
            let mut broken = entries.clone();
            mono_entry(&mut broken, 32)["info"]["props"]["object.serial"] = json!(serial);
            let g = graph_from(&broken);
            let result = g.playback(42, 1000, 110).and_then(|s|
                g.receiver(64, 1000, "isolated").and_then(|d|
                    g.check_active_format(s, d, format.as_ref(), links)));
            assert!(result.is_err(), "ambiguous serial {serial}");
        }
        // Loss of the current game's playback never substitutes a different
        // game's output or the unrelated source (microphone/monitor).
        let mut no_game = entries.clone();
        no_game.retain(|e| e["id"] != json!(11));
        assert!(graph_from(&no_game).playback(42, 1000, 110).is_err());
        assert!(graph_from(&no_game).playback(77, 1000, 310).is_err());

        // Known game switch revokes the old admission before buffered PCM and
        // before a distinct game can acquire a fresh, explicit receipt.
        let live = Arc::new(AtomicBool::new(true));
        let seen = live.clone();
        let old = RecordingAudioReceipt::confirm(
            &Scope(1, 7, 8, "test-output"), 2, owner(), true,
            Arc::new(move || seen.load(Ordering::Acquire)),
        ).unwrap();
        let old_scope = Scope(1, 7, 8, "test-output");
        let next_scope = Scope(1, 9, 10, "test-output");
        let stamp = 5_000_000_000;
        evidence::publish(&old.0, evidence::sample_route(|| Ok(stamp), || Ok(()), || Ok(())).unwrap(), || Ok(stamp)).unwrap();
        assert!(open(&next_scope, 2, &old).is_err());
        assert!(!old.0.used.load(Ordering::Acquire));
        live.store(false, Ordering::Release);
        assert!(delivery::read_if_admitted(&old.0, || -> io::Result<()> { panic!("old game read"); }).is_err());
        old.revoke();
        assert!(old.0.route_evidence.is_retired());
        assert!(open(&old_scope, 2, &old).is_err());
        assert!(RecordingAudioReceipt::confirm(&next_scope, 3, owner(), false, Arc::new(|| true)).is_err());
        let next = RecordingAudioReceipt::confirm(&next_scope, 3, owner(), true, Arc::new(|| true)).unwrap();
        assert!(next.0.current(3));
        assert!(!old.0.current(2));
        assert!(open(&old_scope, 3, &next).is_err());
    }
    // Independent synthetic lifecycle replay; actual recording_audio source
    // and the exact parent packet-epoch predicate are used, no PipeWire.
    fn m52n_pulse(sink:u32)->crate::bigpicture::system::audio_mixer::AppAudioStream {
        use crate::bigpicture::system::audio_mixer::{AppAudioStream,PulseStreamReceipt};
        AppAudioStream {
            app_identity:Default::default(), stream_id:"91".into(),
            app_name:"fixture-game".into(),binary_name:"fixture".into(),
            app_id:Some(7),secure_pid:Some(42),pulse_receipt:Some(PulseStreamReceipt{
                sink,serial:110,game:Some(7),process_pid:None,secure_pid:Some(42),
                observed_gain:true,observed_mute:Some(false),track_owner:None,
            }),volume_pct:100,muted:false,
        }
    }
    fn m52n_buffer(grant:&Admission, gate:Option<&ManualPcmFence>, _layout:InputLayout,
        clock:&mut SampleClock, chunks:&mut PcmChunks, raw:&[u8], when:u64)->io::Result<PcmRead>{
        let mut read=||delivery::read_if_admitted(grant,||clock.observe_read(grant.epoch,when,
            || {
                let mut reader: &[u8] = raw;
                chunks.read_from(&mut reader)
            }));
        match gate {Some(gate)=>gate.read_live(read),None=>read()}
    }
    #[test]
    fn m52n_replay_to_manual_default_change_keeps_only_current_pinned_track(){
        for layout in [InputLayout::Mono,InputLayout::Stereo] {
            let marker=1_000_000_000u64;
            let replay=RecordingAudioReceipt::confirm(&Scope(1,7,8,"game-output"),
                2,owner(),true,Arc::new(||true)).unwrap();
            let rg=&replay.0;
            let hint=observe_pulse_route(rg,&[m52n_pulse(99)],None,false).unwrap();
            evidence::publish(rg,evidence::sample_route(||Ok(marker),||Ok(()),||Ok(())).unwrap(),||Ok(marker)).unwrap();
            let mut rc=SampleClock::after_drain(2,marker).unwrap();
            let mut rbuf=PcmChunks::for_layout(layout);
            let old_bytes=vec![0x47;layout.frame_bytes()*240];
            assert!(matches!(m52n_buffer(rg,None,layout,&mut rc,&mut rbuf,&old_bytes,marker+5_000_000).unwrap(),PcmRead::Partial));
            let late=delivery::finish_stop_tail(rg,0,&mut rc,||Ok(()),||Ok(marker+6_000_000),
                |admit|if admit{Ok(rbuf.take_stop_tail())}else{rbuf.clear();Ok(None)}).unwrap().unwrap();
            assert_eq!(late.pcm,vec![0x47;FRAME_BYTES*240]);
            replay.revoke();
            let gate=Arc::new(ManualPcmFence::default());
            let manual=RecordingAudioReceipt::confirm_with_manual_fence(&Scope(1,7,8,"game-output"),
                3,owner(),true,Arc::new(||true),Some(gate.clone())).unwrap();
            let mg=&manual.0;
            // A global default change which leaves the actual pinned game track
            // on the same sink must not be confused with a source replacement.
            assert_eq!(observe_pulse_route(mg,&[m52n_pulse(99)],Some(hint),true).unwrap(),hint);
            assert_ne!(late.epoch,3); // Parent packet identity is exercised in its own fixture.
            assert!(!rg.current(2) && mg.current(3));
            let start=marker+20_000_000;
            evidence::publish(mg,evidence::sample_route(||Ok(start),||Ok(()),||Ok(())).unwrap(),||Ok(start)).unwrap();
            let mut mc=SampleClock::after_drain(3,start).unwrap();
            let mut mbuf=PcmChunks::for_layout(layout);
            let new_bytes=vec![0x29;layout.frame_bytes()*330+1];
            assert!(matches!(m52n_buffer(mg,Some(&gate),layout,&mut mc,&mut mbuf,&new_bytes,start+7_000_000).unwrap(),PcmRead::Partial));
            let now=Instant::now(); assert!(gate.begin_tail(now,now+std::time::Duration::from_secs(2)));
            // Late old-route answer pins loss only to the replay receipt.
            assert!(observe_pulse_route(rg,&[m52n_pulse(100)],Some(hint),true).is_err());
            assert!(rg.source_fence.lost()); assert!(!mg.source_fence.lost());
            assert!(gate.read_live::<()>(||panic!("manual stop may not read after fence")).is_err());
            let tail=delivery::finish_stop_tail(mg,0,&mut mc,||Ok(()),||Ok(start+8_000_000),
                |admit|if admit{Ok(mbuf.take_stop_tail())}else{mbuf.clear();Ok(None)}).unwrap().unwrap();
            assert_eq!(tail.epoch,3); assert_eq!(tail.pts_ns,start);
            assert_eq!(tail.pcm,vec![0x29;FRAME_BYTES*330]);
            assert_eq!(tail.epoch,3);
            let mut written=Vec::new();
            mg.source_fence.submit_generation(tail.source_generation,true,||gate.write_tail(||{
                written.extend_from_slice(&tail.pcm); Ok(())
            })).unwrap();
            assert_eq!(written,tail.pcm);
            // If the physical game route really migrates, the same tail may
            // not be submitted even if already timestamped; no late new write.
            assert!(observe_pulse_route(mg,&[m52n_pulse(100)],Some(hint),true).is_err());
            assert!(mg.source_fence.submit_generation(tail.source_generation,true,||gate.write_tail(||{
                panic!("a changed pinned route may not write");
                #[allow(unreachable_code)] Ok(())
            })).is_err());
        }
    }
    fn m52n_full_prefence_packet(layout:InputLayout){
        {
            let start=2_000_000_000;
            let gate=Arc::new(ManualPcmFence::default());
            let receipt=RecordingAudioReceipt::confirm_with_manual_fence(
                &Scope(1,7,8,"game-output"),3,owner(),true,Arc::new(||true),Some(gate.clone())).unwrap();
            let grant=&receipt.0;
            let hint=observe_pulse_route(grant,&[m52n_pulse(99)],None,false).unwrap();
            evidence::publish(grant,evidence::sample_route(||Ok(start),||Ok(()),||Ok(())).unwrap(),||Ok(start)).unwrap();
            let mut clock=SampleClock::after_drain(3,start).unwrap(); let mut chunks=PcmChunks::for_layout(layout);
            let raw=vec![0x21;layout.chunk_bytes()];
            // Backend::next read phase: a complete block has left PcmChunks.
            let PcmRead::Packet(mut pcm)=m52n_buffer(grant,Some(&gate),layout,&mut clock,&mut chunks,&raw,start+20_000_000).unwrap() else{panic!("full block")};
            assert_eq!(pcm,vec![0x21;CHUNK_BYTES]); assert!(chunks.0.is_empty());
            let now=Instant::now(); assert!(gate.begin_tail(now,now+std::time::Duration::from_secs(2)));
            // Same observed route, only global default may change. No physical
            // route/source fault, permission revocation or clock rollback.
            assert!(observe_pulse_route(grant,&[m52n_pulse(99)],Some(hint),true).is_ok());
            // Exact next() buffered packet verification and clock commit.
            let now_ns=delivery::validate_pcm(&mut pcm,||delivery::verify_buffered(
                grant,||Ok(()),||Ok(start+20_000_000))).unwrap();
            let packet=grant.source_fence.observe_generation(Some(0),||clock.finish_live_read(
                3,0,now_ns,None,&mut pcm)).unwrap();
            assert_eq!(packet.pcm,vec![0x21;CHUNK_BYTES]);
            assert_eq!((packet.epoch,packet.pts_ns,packet.end_ns()),(3,start,Some(start+20_000_000)));
            // The held packet is separate from the now-empty receiver tail.
            assert!(delivery::finish_stop_tail(grant,0,&mut clock,||Ok(()),||Ok(start+21_000_000),
                |admit|if admit{Ok(chunks.take_stop_tail())}else{chunks.clear();Ok(None)}).unwrap().is_none());
            let mut written=Vec::new();
            grant.source_fence.submit_generation(packet.source_generation,true,||gate.write_tail(||{
                written.extend_from_slice(&packet.pcm);Ok(())
            })).unwrap();
            assert_eq!(written,vec![0x21;CHUNK_BYTES]);
            assert!(gate.read_live::<()>(||panic!("no new read")).is_err());
            assert!(observe_pulse_route(grant,&[m52n_pulse(100)],Some(hint),true).is_err());
            assert!(grant.source_fence.submit_generation(packet.source_generation,true,||
                gate.write_tail::<()>(||panic!("real route change cannot write"))).is_err());
        }
    }

    #[test]
    fn m52n_full_prefence_packet_should_not_be_discarded_mono(){m52n_full_prefence_packet(InputLayout::Mono);}
    #[test]
    fn m52n_full_prefence_packet_should_not_be_discarded_stereo(){m52n_full_prefence_packet(InputLayout::Stereo);}


    #[test]
    fn m52n_buffered_delivery_requires_real_current_proof_and_does_not_reopen_live_gate(){
        for fault in ["route","owner","wake","expired","gate","scope"] {
            let live=Arc::new(AtomicBool::new(true));let witness=live.clone();
            let (receipt,gate,mut clock,mut chunks)=buffered_audio_with_scope(
                Arc::new(move||witness.load(Ordering::Acquire)));
            let g=&receipt.0;
            // Complete existing 24-frame prefix while still live.
            let raw=vec![0x54;(960-24)*FRAME_BYTES];
            let PcmRead::Packet(mut pcm)=m52n_buffer(g,Some(&gate),InputLayout::Stereo,&mut clock,
                &mut chunks,&raw,M30Q_ORIGIN+20_000_000).unwrap() else {panic!("full packet")};
            let now=Instant::now();assert!(gate.begin_tail(now,now+std::time::Duration::from_secs(2)));
            // Live recheck identifies the explicit fence, without purging.
            let e=delivery::verify(g,||panic!("no live owner check"),||panic!("no live clock")).unwrap_err();
            assert!(e.get_ref().is_some_and(|c|c.is::<ManualLiveReadFenced>()));
            assert!(g.monitor_tail_current());
            match fault {
                "route"=>g.source_fence.retire_observed_source_loss("changed output"),
                "gate"=>gate.retire(),
                "scope"=>live.store(false,Ordering::Release),
                _=>{},
            }
            let result=delivery::validate_pcm(&mut pcm,||delivery::verify_buffered(g,
                ||if fault=="owner"{Err(denied("owner lost"))}else{Ok(())},
                ||match fault{"wake"=>Err(denied("wake changed")),
                    "expired"=>Ok(M30Q_ORIGIN+650_000_001),_=>Ok(M30Q_ORIGIN+21_000_000)}));
            assert!(result.is_err(),"{fault}");
            assert!(pcm.iter().all(|&b|b==0),"{fault} left PCM");
        }
    }


    #[test]
    fn m55g_stale_rejoin_never_consumes_raw_bytes_of_another_episode() {
        let epoch = 7;
        let pause = 5_000_000_000;
        let anchor = pause + 20_000_000;
        for layout in [InputLayout::Mono, InputLayout::Stereo] {
            for case in ["generation", "anchor", "deadline", "already-used"] {
                let fence = PcmSourceFence::default();
                fence.pause(pause, true, Some(0), || true).unwrap();
                fence.resume(anchor).unwrap();
                let proof = fence.proved_rejoin_block(0, anchor, || true).unwrap();
                let (generation, clock_anchor) = match case {
                    "generation" => {
                        fence.pause(anchor + 1, true, Some(1), || true).unwrap();
                        fence.resume(anchor + 2).unwrap();
                        (2, anchor + 2)
                    }
                    "anchor" => (1, anchor + 1),
                    _ => (1, anchor),
                };
                let mut clock = SampleClock::after_drain(epoch, clock_anchor).unwrap();
                if case == "already-used" {
                    let mut full = vec![0; CHUNK_BYTES];
                    clock.finish_live_read(epoch, generation, anchor + 20_000_000,
                        Some(proof), &mut full).unwrap();
                }
                let now = match case {
                    "deadline" => proof.deadline_ns,
                    "already-used" => anchor + 20_000_001,
                    _ => clock_anchor + 1,
                };
                let mut chunks = PcmChunks::for_layout(layout);
                let raw = [0x73, 0x22, 0x19];
                let mut remaining = raw.as_slice();
                let mut reads = 0;
                let result = fence.observe_generation(Some(generation), || {
                    clock.read_live_step(epoch, generation, now, Some(proof), || {
                        reads += 1;
                        chunks.read_from(&mut remaining)
                    })
                });
                assert_eq!(reads, 0, "{case}/{layout:?}: proof must fail before any raw read");
                assert_eq!(remaining, raw);
                assert!(chunks.0.is_empty());
                assert_eq!(result.err().unwrap().kind(), if case == "deadline" {
                    io::ErrorKind::TimedOut
                } else { io::ErrorKind::InvalidData });
                assert!(fence.lost());
                assert!(fence.submit_generation::<()>(generation, true,
                    || panic!("failed proof may not submit a tail")).is_err());
            }
        }
    }

    #[test]
    fn m55g_valid_rejoin_short_reads_idle_and_tail_preserve_byte_order() {
        let epoch = 7;
        let pause = 6_000_000_000;
        let anchor = pause + 20_000_000;
        for layout in [InputLayout::Mono, InputLayout::Stereo] {
            let fence = PcmSourceFence::default();
            fence.pause(pause, true, Some(0), || true).unwrap();
            fence.resume(anchor).unwrap();
            let proof = fence.proved_rejoin_block(0, anchor, || true).unwrap();
            let mut clock = SampleClock::after_drain(epoch, anchor).unwrap();
            let mut chunks = PcmChunks::for_layout(layout);
            let raw: Vec<u8> = (0..layout.chunk_bytes()).map(|i| (i % 251) as u8).collect();
            let normalized = |raw: &[u8]| -> Vec<u8> {
                if layout == InputLayout::Stereo { raw.to_vec() }
                else { raw.chunks_exact(2).flat_map(|pair| [pair[0],pair[1],pair[0],pair[1]]).collect() }
            };
            let mut step = |ns, reader: &mut dyn io::Read| {
                // Production receiver's concrete Read is represented by an
                // ordinary &mut dyn Read behind a sized reference here.
                let mut reader = reader;
                fence.observe_generation(Some(1), || clock.read_live_step(
                    epoch, 1, ns, Some(proof), || chunks.read_from(&mut reader)))
            };
            assert!(matches!(step(anchor+1,&mut PipeSignal(io::ErrorKind::WouldBlock)).unwrap(),PcmRead::Empty(0)));
            assert!(matches!(step(anchor+2,&mut &raw[..3]).unwrap(),PcmRead::Partial));
            assert!(matches!(step(anchor+3,&mut PipeSignal(io::ErrorKind::Interrupted)).unwrap(),PcmRead::Interrupted));
            assert!(matches!(step(anchor+4,&mut PipeSignal(io::ErrorKind::WouldBlock)).unwrap(),
                PcmRead::Empty(n) if n/FRAME_BYTES==3/layout.frame_bytes()));
            let PcmRead::Packet(mut bytes) = step(anchor+20_000_000,&mut &raw[3..]).unwrap()
                else { panic!("entire first resumed block") };
            assert!(chunks.0.is_empty());
            assert_eq!(bytes, normalized(&raw));
            let packet = fence.observe_generation(Some(1), || clock.finish_live_read(
                epoch, 1, anchor+20_000_000,Some(proof),&mut bytes)).unwrap();
            assert_eq!((packet.pts_ns,packet.end_ns(),packet.source_generation),
                (anchor,Some(anchor+20_000_000),1));
            assert_eq!(packet.pcm,normalized(&raw));

            // Once this first packet completed, ordinary ongoing reads do
            // not carry a first-block proof. A partial next block + odd byte
            // may be drained only upon the existing ordinary stop fence.
            let tail_raw = &raw[..layout.frame_bytes()*3+1];
            let mut input = tail_raw;
            assert!(matches!(fence.observe_generation(Some(1), || clock.read_live_step(
                epoch,1,anchor+21_000_000,None,||chunks.read_from(&mut input))).unwrap(),
                PcmRead::Partial));
            let gate = ManualPcmFence::default();
            let now = Instant::now();
            assert!(gate.begin_tail(now,now+std::time::Duration::from_secs(1)));
            assert!(gate.read_live::<()>(||panic!("stop cannot issue a fresh read")).is_err());
            let tail = fence.finish_ordinary_stop(1, || {
                let pcm=chunks.take_stop_tail().expect("exact complete frames only");
                clock.finish_tail(epoch,anchor+22_000_000,pcm)
            }).unwrap();
            assert_eq!(tail.pcm,normalized(&tail_raw[..layout.frame_bytes()*3]));
            assert_eq!(tail.pts_ns,anchor+20_000_000);
            assert!(chunks.0.is_empty() && clock.retired);
            assert!(fence.finish_ordinary_stop::<()>(1,||panic!("duplicate stop")).is_err());
        }
    }

}
