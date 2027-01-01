//! Linux transport: one managed player, one pinned file per selection, one private IPC peer.
//! No shell, playlists, external references, player scripts, URLs or persistent playlist.
use super::*;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    ffi::{CString, OsStr},
    fs::{self, File, Metadata},
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt, net::UnixStream, process::CommandExt},
    },
    path::Component,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError},
    thread,
};

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "local track unavailable")
}
fn open_at(parent: &File, name: &OsStr, directory: bool) -> io::Result<File> {
    let name = CString::new(name.as_bytes()).map_err(|_| denied())?;
    let flags = libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | if directory {
            libc::O_DIRECTORY | libc::O_RDONLY
        } else {
            libc::O_PATH
        };
    // Each single component is opened relative to an already held directory descriptor.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn root_dir(path: &Path) -> io::Result<File> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(denied());
    }
    let mut dir = File::open("/")?;
    for c in parts {
        let Component::Normal(n) = c else {
            return Err(denied());
        };
        dir = open_at(&dir, n, true)?;
    }
    Ok(dir)
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Stamp(u64, u64, u64, i64, i64);
fn stamp(m: &Metadata) -> Stamp {
    Stamp(m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())
}
struct Track {
    rel: PathBuf,
    title: String,
    format: &'static str,
    stamp: Stamp,
}
struct Album {
    dir: File,
    tracks: Vec<Track>,
}

// Probe only the selected relative path. The returned handle stays pinned to
// the inspected inode; neither the display title nor the queue index is proof.
fn validate_entry<T>(
    track: &Track,
    inspect: impl FnOnce(&Path) -> io::Result<(T, bool, Stamp)>,
) -> io::Result<T> {
    let (entry, regular, current) = inspect(&track.rel)?;
    if !regular || current.2 == 0 || current != track.stamp {
        return Err(denied());
    }
    Ok(entry)
}
fn format(path: &Path) -> Option<&'static str> {
    use local::soundtrack::AudioFormat::*;
    Some(match local::soundtrack::AudioFormat::from_path(path)? {
        Mp3 => "mp3",
        Flac => "flac",
        Wav => "wav",
        Ogg => "ogg",
        M4a => "mov",
    })
}
fn title(path: &Path) -> String {
    path.file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .take(180)
        .collect()
}
fn scan(root: &Path, live: impl Fn() -> bool) -> io::Result<Album> {
    let root = root_dir(root)?;
    let mut stack = vec![(root.try_clone()?, PathBuf::new(), 0usize)];
    let mut dirs = HashSet::new();
    let mut tracks = Vec::new();
    let mut visited = 0usize;
    while let Some((dir, base, depth)) = stack.pop() {
        let m = dir.metadata()?;
        if !dirs.insert((m.dev(), m.ino())) {
            continue;
        }
        let pinned = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        for entry in fs::read_dir(&pinned)? {
            visited += 1;
            if visited > 32768 || !live() {
                return Err(denied());
            }
            let entry = entry?;
            let n = entry.file_name();
            let rel = base.join(&n);
            let m = fs::symlink_metadata(pinned.join(&n))?;
            if m.is_dir() && depth < 32 {
                if let Ok(child) = open_at(&dir, &n, true) {
                    stack.push((child, rel, depth + 1));
                }
            } else if m.is_file()
                && m.len() != 0
                && let Some(fmt) = format(&rel)
            {
                let name = title(&rel);
                if !name.trim().is_empty() {
                    tracks.push(Track {
                        rel,
                        title: name,
                        format: fmt,
                        stamp: stamp(&m),
                    });
                }
            }
        }
    }
    // Stable album order across filesystems. Numeric runs order naturally for Disc/Track 2 vs 10.
    tracks.sort_by(|a, b| natural(a.rel.as_os_str().as_bytes(), b.rel.as_os_str().as_bytes()));
    Ok(Album { dir: root, tracks })
}
fn natural(mut a: &[u8], mut b: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let tie = a.cmp(b);
    while !a.is_empty() && !b.is_empty() {
        if a[0].is_ascii_digit() && b[0].is_ascii_digit() {
            let na = a.iter().take_while(|v| v.is_ascii_digit()).count();
            let nb = b.iter().take_while(|v| v.is_ascii_digit()).count();
            let da = &a[a[..na].iter().take_while(|v| **v == b'0').count()..na];
            let db = &b[b[..nb].iter().take_while(|v| **v == b'0').count()..nb];
            match da.len().cmp(&db.len()).then_with(|| da.cmp(db)) {
                Equal => {}
                x => return x,
            }
            a = &a[na..];
            b = &b[nb..];
        } else {
            match a[0].to_ascii_lowercase().cmp(&b[0].to_ascii_lowercase()) {
                Equal => {}
                x => return x,
            }
            a = &a[1..];
            b = &b[1..];
        }
    }
    a.len().cmp(&b.len()).then(tie)
}
// The detail list orders groups, discs, track numbers and formats. A second
// directory walk can return a different order or new files. The list only
// supplies order: every playable entry still comes from the pinned scan.
fn presented_queue(
    tracks: Vec<Track>,
    shown: &local::soundtrack::SoundtrackAlbum,
    selected: &Path,
    intent: PlaybackIntent,
) -> io::Result<(Vec<Track>, usize)> {
    let mut available: std::collections::HashMap<_, _> = tracks
        .into_iter()
        .map(|track| (track.rel.clone(), track))
        .collect();
    let mut queue = Vec::with_capacity(available.len().min(shown.tracks.len()));
    for row in &shown.tracks {
        if available.is_empty() {
            break;
        }
        let Ok(rel) = row.path.strip_prefix(&shown.root_dir) else {
            continue;
        };
        if let Some(track) = available.remove(rel)
            && track.stamp.2 == row.size_bytes
            && local::soundtrack::AudioFormat::from_path(rel) == Some(row.format)
        {
            queue.push(track);
        }
    }
    // Album continuation is an authorization for this exact ordered list.
    // A stale row means no automatic play; never build a shortened queue.
    if intent == PlaybackIntent::Album && queue.len() != shown.tracks.len() {
        return Err(denied());
    }
    // A vanished selection must not silently become the next track at its
    // old index. Previous and next skip any missing neighbours.
    let index = queue
        .iter()
        .position(|track| track.rel == selected)
        .ok_or_else(denied)?;
    Ok((queue, index))
}

impl Album {
    fn current_root(&self, root: &Path) -> io::Result<File> {
        let pinned = self.dir.metadata()?;
        let dir = root_dir(root)?;
        let current = dir.metadata()?;
        if (pinned.dev(), pinned.ino()) != (current.dev(), current.ino()) {
            return Err(denied());
        }
        Ok(dir)
    }

    fn pinned_entry(mut dir: File, track: &Track) -> io::Result<File> {
        validate_entry(track, |relative| {
            let mut parts = relative.components().peekable();
            while let Some(c) = parts.next() {
                let Component::Normal(n) = c else {
                    return Err(denied());
                };
                if parts.peek().is_some() {
                    dir = open_at(&dir, n, true)?;
                } else {
                    let entry = open_at(&dir, n, false)?;
                    let m = entry.metadata()?;
                    return Ok((entry, m.is_file(), stamp(&m)));
                }
            }
            Err(denied())
        })
    }

    fn verify_source(&self, root: &Path, track: &Track) -> io::Result<()> {
        // O_PATH + metadata only: do not re-open the audio stream on readback.
        Self::pinned_entry(self.current_root(root)?, track).map(drop)
    }

    fn file(&self, root: &Path, track: &Track) -> io::Result<File> {
        let entry = Self::pinned_entry(self.current_root(root)?, track)?;
        // Only open the exact inode already checked as regular; a replaced
        // device node is never opened for input, and symlinks are not followed.
        let readable = File::open(format!("/proc/self/fd/{}", entry.as_raw_fd()))?;
        if stamp(&readable.metadata()?) == track.stamp {
            Ok(readable)
        } else {
            Err(denied())
        }
    }
}
// This handle identifies the exact spawned process, not a reusable PID. Dropping
// the current UI grant silences its child immediately even if the worker is blocked
// collecting readback. The worker alone waits/reaps. Unsupported kernels fail closed.
pub(super) struct Revoker(File);
impl Revoker {
    fn arm(s: &Shared, token: u64, child: &Child) -> io::Result<()> {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0u32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let guard = Self(unsafe { File::from_raw_fd(fd as i32) });
        let mut v = s.lock().map_err(|_| denied())?;
        let a = v.as_mut().filter(|a| a.token == token).ok_or_else(denied)?;
        a.child = Some(guard);
        Ok(())
    }
}
impl Drop for Revoker {
    fn drop(&mut self) {
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            );
        }
    }
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
fn audio_output(v: &Value) -> bool {
    v.get("samplerate")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0)
        && v.get("format")
            .and_then(Value::as_str)
            .is_some_and(|x| !x.trim().is_empty())
        && (v
            .get("channel-count")
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0)
            || v.get("channels")
                .and_then(Value::as_str)
                .is_some_and(|x| !x.trim().is_empty()))
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EndLatch {
    NaturalEof,
    PausedSeekEof,
    Invalid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlaybackEnd {
    None,
    Eof,
    PausedSeekEof,
}

// One event latch belongs to one private socket and one fixed stdin entry.
// Never infer EOF from a process exit, a property going absent, or a reply ID.
#[derive(Default)]
struct PlaybackEvents {
    entry: Option<u64>,
    saw_start: bool,
    playing_at: Option<ClockStamp>,
    paused_seek_at: Option<ClockStamp>,
    end: Option<EndLatch>,
    end_at: Option<ClockStamp>,
}
impl PlaybackEvents {
    fn observe(&mut self, msg: &Value, now: impl Into<ClockStamp>) {
        let now=now.into();
        if msg.get("request_id").is_some() {
            return;
        }
        let entry = || msg.get("playlist_entry_id").and_then(Value::as_u64).filter(|id| *id != 0);
        match msg.get("event").and_then(Value::as_str) {
            Some("start-file") => {
                if self.saw_start {
                    self.end = Some(EndLatch::Invalid);
                }
                self.saw_start = true;
                self.bind_entry(entry());
            }
            Some("end-file") => {
                self.end_at=Some(now);
                let valid_eof = self.end.is_none()
                    && self.entry.is_some()
                    && self.entry == entry()
                    && msg.get("reason").and_then(Value::as_str) == Some("eof")
                    && msg.get("file_error").is_none_or(Value::is_null);
                self.end = Some(if !valid_eof {
                    EndLatch::Invalid
                } else if self.playing_at.is_some_and(|at| now.fresh_since(at)) {
                    EndLatch::NaturalEof
                } else if self.paused_seek_at.is_some_and(|at| now.fresh_since(at)) {
                    EndLatch::PausedSeekEof
                } else {
                    EndLatch::Invalid
                });
            }
            Some("shutdown" | "queue-overflow") => self.end = Some(EndLatch::Invalid),
            _ => {}
        }
    }

    // A cold process may have started the entry before the IPC client saw
    // start-file. The same peer can independently identify its sole fd entry.
    fn bind_playlist(&mut self, value: &Value) {
        if value.is_null() {
            return;
        }
        let entry = value.as_array().and_then(|rows| {
            let [row] = rows.as_slice() else { return None };
            (row.get("filename").and_then(Value::as_str) == Some("fd://0")
                && (row.get("playing").and_then(Value::as_bool) == Some(true)
                    || row.get("current").and_then(Value::as_bool) == Some(true)))
                .then(|| row.get("id").and_then(Value::as_u64))
                .flatten()
        });
        self.bind_entry(entry.filter(|id| *id != 0));
    }

    fn bind_entry(&mut self, entry: Option<u64>) {
        if entry.is_none() || self.end.is_some() || self.entry.is_some_and(|id| Some(id) != entry) {
            self.end = Some(EndLatch::Invalid);
        } else {
            self.entry = entry;
        }
    }

    fn note_readback(&mut self, paused: Option<bool>, now: impl Into<ClockStamp>) {
        match paused {
            Some(false) => {
                self.playing_at = Some(now.into());
                self.paused_seek_at = None;
            }
            Some(true) => {
                self.playing_at = None;
                self.paused_seek_at = None;
            }
            // An EOF can remove path/output during the successive RPCs;
            // let the prior authenticated, short-lived readback age out.
            None => {}
        }
    }

    fn arm_paused_seek(&mut self, now: ClockStamp) {
        self.playing_at = None;
        self.paused_seek_at = Some(now);
    }

    fn end_state(&self, now: ClockStamp) -> io::Result<PlaybackEnd> {
        match self.end {
            None => Ok(PlaybackEnd::None),
            Some(EndLatch::Invalid) => Err(denied()),
            Some(EndLatch::NaturalEof) => {
                if self.end_at.is_some_and(|at| now.fresh_since(at)) {
                    Ok(PlaybackEnd::Eof)
                } else {
                    Err(denied())
                }
            }
            Some(EndLatch::PausedSeekEof) => {
                if self.end_at.is_some_and(|at| now.fresh_since(at)) {
                    Ok(PlaybackEnd::PausedSeekEof)
                } else {
                    Err(denied())
                }
            }
        }
    }

    fn end_current(&self, now: ClockStamp) -> io::Result<bool> {
        match self.end_state(now)? {
            PlaybackEnd::None => Ok(false),
            PlaybackEnd::Eof => Ok(true),
            PlaybackEnd::PausedSeekEof => Err(denied()),
        }
    }
    #[cfg(test)]
    fn end(&self) -> io::Result<bool> {
        match self.end {
            Some(EndLatch::NaturalEof) => Ok(true),
            Some(EndLatch::PausedSeekEof | EndLatch::Invalid) => Err(denied()),
            None => Ok(false),
        }
    }
}

enum ReadbackProbe {
    Confirmed(bool, ClockValues, PlayerMix),
    OutputAbsent,
    Unavailable,
}

enum PlaybackRead {
    State(Option<(bool,ClockValues,PlayerMix)>),
    OutputAbsent,
    Eof,
    PausedSeekEof,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SeekOutcome {
    Accepted(u64),
    NotAccepted,
    Eof,
    PausedEof,
}

fn rpc_exchange<S: Read + Write>(
    ipc: &mut BufReader<S>, serial: &mut u64, events: &mut PlaybackEvents, command: Value,
) -> io::Result<Option<Value>> {
    *serial = serial.checked_add(1).ok_or_else(denied)?;
    let mut bytes = serde_json::to_vec(&json!({"command":command,"request_id":*serial}))
        .map_err(|_| denied())?;
    bytes.push(b'\n');
    ipc.get_mut().write_all(&bytes)?;
    for _ in 0..64 {
        let mut line = Vec::new();
        let n = (&mut *ipc).take(32769).read_until(b'\n', &mut line)?;
        if n == 0 || n > 32768 || line.last() != Some(&b'\n') {
            return Err(denied());
        }
        let msg: Value = serde_json::from_slice(&line).map_err(|_| denied())?;
        events.observe(&msg, ClockStamp::now());
        if msg.get("request_id").and_then(Value::as_u64) != Some(*serial) {
            continue;
        }
        let error = msg.get("error").and_then(Value::as_str)
            .filter(|e| !e.trim().is_empty()).ok_or_else(denied)?;
        return Ok((error == "success").then(|| msg.get("data").cloned().unwrap_or(Value::Null)));
    }
    Err(denied())
}

fn get_peer<S: Read + Write>(
    ipc: &mut BufReader<S>, serial: &mut u64, events: &mut PlaybackEvents, name: &str,
) -> io::Result<Value> {
    Ok(rpc_exchange(ipc, serial, events, json!(["get_property", name]))?
        .unwrap_or(Value::Null))
}

fn pause_peer<S: Read + Write>(
    ipc: &mut BufReader<S>, serial: &mut u64, events: &mut PlaybackEvents, on: bool,
) -> io::Result<bool> {
    // Neither acceptance nor refusal re-arms EOF. Require unpaused readback.
    events.playing_at = None;
    events.paused_seek_at = None;
    Ok(rpc_exchange(ipc, serial, events, json!(["set_property", "pause", on]))?.is_some())
}

fn set_mixer_peer<S: Read + Write>(
    ipc: &mut BufReader<S>,
    serial: &mut u64,
    events: &mut PlaybackEvents,
    property: &'static str,
    value: Value,
) -> io::Result<bool> {
    // Only per-player software properties, never ao-volume, ao-mute or a device endpoint.
    if !matches!(property, "volume" | "mute") {
        return Err(denied());
    }
    let reply = rpc_exchange(ipc, serial, events, json!(["set_property", property, value]));
    if matches!(events.end_state(ClockStamp::now())?, PlaybackEnd::Eof) {
        return Ok(false);
    }
    Ok(reply?.is_some())
}

fn mixer_peer<S: Read + Write>(
    ipc: &mut BufReader<S>, serial: &mut u64, events: &mut PlaybackEvents,
) -> io::Result<PlayerMix> {
    let volume = get_peer(ipc, serial, events, "volume")?
        .as_f64()
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
        .map(|v| v.round() as u8);
    Ok(PlayerMix { volume, muted: get_peer(ipc, serial, events, "mute")?.as_bool() })
}

fn clock_values_peer<S: Read + Write>(
    ipc: &mut BufReader<S>, serial: &mut u64, events: &mut PlaybackEvents,
) -> io::Result<ClockValues> {
    let position = milliseconds(&get_peer(ipc, serial, events, "time-pos")?);
    let duration = milliseconds(&get_peer(ipc, serial, events, "duration")?);
    let seekable = get_peer(ipc, serial, events, "seekable")?.as_bool() == Some(true);
    Ok(ClockValues::new(position, duration, seekable))
}

fn readback_peer<S: Read + Write>(
    ipc: &mut BufReader<S>, serial: &mut u64, events: &mut PlaybackEvents,
) -> io::Result<ReadbackProbe> {
    let began = ClockStamp::now();
    let path = get_peer(ipc, serial, events, "path")?;
    if path.as_str() != Some("fd://0") {
        // A disappearing path can be part of normal teardown. Another
        // path is never evidence for this player's pinned entry.
        if !path.is_null() {
            events.playing_at = None;
            events.paused_seek_at = None;
            if events.end.is_some() {
                events.end = Some(EndLatch::Invalid);
                return Err(denied());
            }
        }
        return Ok(ReadbackProbe::Unavailable);
    }
    let ao = get_peer(ipc, serial, events, "current-ao")?;
    if ao.as_str() != Some("pipewire") {
        if !ao.is_null() {
            events.playing_at = None;
            events.paused_seek_at = None;
            if events.end.is_some() {
                events.end = Some(EndLatch::Invalid);
                return Err(denied());
            }
            return Ok(ReadbackProbe::Unavailable);
        }
        return Ok(ReadbackProbe::OutputAbsent);
    }
    if !audio_output(&get_peer(ipc, serial, events, "audio-out-params")?) {
        return Ok(ReadbackProbe::OutputAbsent);
    }
    let Some(paused) = get_peer(ipc, serial, events, "pause")?.as_bool() else {
        return Ok(ReadbackProbe::Unavailable);
    };
    let values = clock_values_peer(ipc, serial, events)?;
    let mix = mixer_peer(ipc, serial, events)?;
    Ok(if ClockStamp::now().fresh_since(began) {
        ReadbackProbe::Confirmed(paused, values, mix)
    } else {
        ReadbackProbe::Unavailable
    })
}

fn truth_peer<S: Read + Write>(
    ipc: &mut BufReader<S>, serial: &mut u64, events: &mut PlaybackEvents,
) -> io::Result<PlaybackRead> {
    match events.end_state(ClockStamp::now())? {
        PlaybackEnd::Eof => return Ok(PlaybackRead::Eof),
        PlaybackEnd::PausedSeekEof => return Ok(PlaybackRead::PausedSeekEof),
        PlaybackEnd::None => {}
    }
    let read = readback_peer(ipc, serial, events);
    // The final metadata RPC may lose its reply after a positively
    // authenticated EOF. Classify that exact current event first.
    match events.end_state(ClockStamp::now())? {
        PlaybackEnd::Eof => return Ok(PlaybackRead::Eof),
        PlaybackEnd::PausedSeekEof => return Ok(PlaybackRead::PausedSeekEof),
        PlaybackEnd::None => {}
    }
    match read? {
        ReadbackProbe::Confirmed(paused, values, mix) => {
            events.note_readback(Some(paused), ClockStamp::now());
            Ok(PlaybackRead::State(Some((paused, values, mix))))
        }
        ReadbackProbe::OutputAbsent => {
            events.note_readback(None, ClockStamp::now());
            Ok(PlaybackRead::OutputAbsent)
        }
        ReadbackProbe::Unavailable => {
            events.note_readback(None, ClockStamp::now());
            Ok(PlaybackRead::State(None))
        }
    }
}

fn seek_peer<S: Read + Write>(
    ipc: &mut BufReader<S>,
    serial: &mut u64,
    events: &mut PlaybackEvents,
    target: u64,
    was_paused: bool,
    live: impl FnOnce(ClockValues) -> bool,
) -> io::Result<SeekOutcome> {
    // The property RPCs may take long enough to retire the current press or hit EOF.
    // Classify authenticated EOF before deciding whether to seek or reject.
    match events.end_state(ClockStamp::now())? {
        PlaybackEnd::Eof => return Ok(SeekOutcome::Eof),
        PlaybackEnd::PausedSeekEof => return Ok(SeekOutcome::PausedEof),
        PlaybackEnd::None => {}
    }
    let clock = clock_values_peer(ipc, serial, events);
    match events.end_state(ClockStamp::now())? {
        PlaybackEnd::Eof => return Ok(SeekOutcome::Eof),
        PlaybackEnd::PausedSeekEof => return Ok(SeekOutcome::PausedEof),
        PlaybackEnd::None => {}
    }
    let clock = clock?;
    let Some(origin) = clock.position_ms else {
        return Ok(SeekOutcome::NotAccepted);
    };
    if !clock.admits(target) || !live(clock) {
        return Ok(SeekOutcome::NotAccepted);
    }
    if was_paused {
        events.arm_paused_seek(ClockStamp::now());
    }
    // This reply authenticates the request, never its resulting position.
    let reply = rpc_exchange(ipc, serial, events, json!(["seek", target as f64 / 1000.0, "absolute+exact"]));
    match events.end_state(ClockStamp::now())? {
        PlaybackEnd::Eof => return Ok(SeekOutcome::Eof),
        PlaybackEnd::PausedSeekEof => return Ok(SeekOutcome::PausedEof),
        PlaybackEnd::None => {}
    }
    if reply?.is_some() {
        Ok(SeekOutcome::Accepted(origin))
    } else {
        if was_paused {
            events.paused_seek_at = None;
        }
        Ok(SeekOutcome::NotAccepted)
    }
}

fn apply_plan_setting(
    plan: &mut PlaybackPlan,
    intent: PlaybackIntent,
    idx: usize,
    change: SettingChange,
) -> bool {
    match change {
        SettingChange::Repeat { from } => {
            let album = intent == PlaybackIntent::Album;
            if plan.repeat != from || (!album && from == RepeatMode::All) {
                return false;
            }
            plan.repeat = from.next(album);
            true
        }
        SettingChange::Shuffle { from } => {
            if intent != PlaybackIntent::Album || plan.order.len() <= 1 || plan.shuffle != from {
                return false;
            }
            use std::hash::BuildHasher;
            let random = std::collections::hash_map::RandomState::new();
            plan.set_shuffle(idx, !from, |entry| random.hash_one(entry));
            true
        }
        SettingChange::Volume { .. } | SettingChange::Mute { .. } => false,
    }
}

fn apply_player_setting_peer<S: Read + Write>(
    ipc: &mut BufReader<S>,
    serial: &mut u64,
    events: &mut PlaybackEvents,
    change: SettingChange,
    plan: &mut PlaybackPlan,
    intent: PlaybackIntent,
    idx: usize,
    settings_for: impl FnOnce(PlayerMix) -> PlayerSettings,
    can_write: impl FnOnce() -> io::Result<bool>,
) -> io::Result<PlaybackEnd> {
    match truth_peer(ipc, serial, events)? {
        PlaybackRead::Eof => Ok(PlaybackEnd::Eof),
        PlaybackRead::PausedSeekEof => Ok(PlaybackEnd::PausedSeekEof),
        PlaybackRead::State(None) | PlaybackRead::OutputAbsent => Ok(PlaybackEnd::None),
        PlaybackRead::State(Some((_, _, mix))) => {
            if can_write()? && change.admits(settings_for(mix)) {
                match change {
                    // An unsupported setting does not justify killing a still
                    // valid session. Next poll reports the real old/new value.
                    SettingChange::Volume { to, .. } => {
                        let _accepted = set_mixer_peer(ipc, serial, events, "volume", json!(to))?;
                    }
                    SettingChange::Mute { from } => {
                        let _accepted = set_mixer_peer(ipc, serial, events, "mute", json!(!from))?;
                    }
                    SettingChange::Repeat { .. } | SettingChange::Shuffle { .. } => {
                        apply_plan_setting(plan, intent, idx, change);
                    }
                }
                return events.end_state(ClockStamp::now());
            }
            Ok(PlaybackEnd::None)
        }
    }
}

struct Player {
    child: Process,
    ipc: BufReader<UnixStream>,
    serial: u64,
    events: PlaybackEvents,
}
impl Player {
    fn start(
        f: File,
        fmt: &'static str,
        s: &Shared,
        token: u64,
        inherited_mix: PlayerMix,
        start_paused:bool,
        live: impl Fn() -> bool,
        before_spawn: impl Fn() -> bool,
    ) -> io::Result<Self> {
        if !live() || !before_spawn() {
            return Err(denied());
        }
        // An inherited Unix socketpair has no filesystem address and admits no second IPC client.
        let (stream, peer) = UnixStream::pair()?;
        let ipc_fd = peer.as_raw_fd();
        if ipc_fd < 3 {
            return Err(denied());
        }
        let parent = unsafe { libc::getpid() };
        let mut cmd = Command::new("/usr/bin/mpv");
        cmd.args([
            "--no-config",
            "--load-scripts=no",
            "--ytdl=no",
            "--no-terminal",
            "--really-quiet",
            "--vid=no",
            "--audio-display=no",
            "--sub-auto=no",
            "--audio-file-auto=no",
            "--access-references=no",
            "--save-position-on-quit=no",
            "--resume-playback=no",
            "--demuxer=lavf",
            "--demuxer-lavf-o=protocol_whitelist=pipe",
            "--ao=pipewire",
            "--pause=yes",
        ]);
        // Single-track repeat also needs the authenticated EOF. With repeat off
        // the default Single still ends without selecting another entry.
        cmd.args(["--idle=yes", "--keep-open=no"]);
        cmd.arg(format!("--demuxer-lavf-format={fmt}"))
            .arg(format!("--input-ipc-client=fd://{ipc_fd}"))
            .args(["--", "fd://0"])
            .stdin(Stdio::from(f))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // The player must not outlive the owning application (even on abrupt exit).
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(ipc_fd, libc::F_SETFD, 0) < 0
                    || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                    || libc::getppid() != parent
                {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        // The preflight deadline governs admission, not the cold-start
        // readback period. Recheck at the actual new-child boundary.
        if !live() || !before_spawn() { return Err(denied()); }
        let child = Process(cmd.spawn()?);
        drop(peer);
        Revoker::arm(s, token, &child.0)?;
        let started = ClockStamp::now();
        // Allow cold player startup on slower handhelds; only this worker waits.
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_millis(140)))?;
        let mut player = Self {
            child,
            ipc: BufReader::new(stream),
            serial: 0,
            events: PlaybackEvents::default(),
        };
        loop {
            if !live()
                || !ClockStamp::now().within(started, Duration::from_secs(3))
                || player.child.0.try_wait()?.is_some()
            {
                return Err(denied());
            }
            if player.get("path")?.as_str() == Some("fd://0") {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        player
            .ipc
            .get_mut()
            .set_read_timeout(Some(Duration::from_millis(140)))?;
        if !live() {
            return Err(denied());
        }
        let playlist = player.get("playlist")?;
        player.events.bind_playlist(&playlist);
        if player.events.end_current(ClockStamp::now())? || !live() { return Err(denied()); }
        // Restore only this worker session's last observed software mix to its
        // replacement private child, while still paused. Never touch an AO/OS mixer.
        if let Some(volume) = inherited_mix.volume {
            if !live() || !player.set_mixer("volume", json!(volume))? {return Err(denied());}
        }
        if let Some(muted) = inherited_mix.muted {
            if !live() || !player.set_mixer("mute", json!(muted))? {return Err(denied());}
        }
        if inherited_mix != PlayerMix::default() {
            let verified = player.mixer()?;
            if inherited_mix.volume.is_some_and(|v| verified.volume != Some(v))
                || inherited_mix.muted.is_some_and(|v| verified.muted != Some(v)) { return Err(denied()); }
        }
        if !live() {
            return Err(denied());
        }
        if !player.pause(start_paused)? { return Err(denied()); }
        Ok(player)
    }
    // A manual replacement needs positive termination of the former child
    // before admitting the new one. Keep the ordinary best-effort Drop as
    // cleanup, but never treat an unconfirmed kill/wait as a successful handoff.
    fn retire_for_handoff(mut self) -> io::Result<()> {
        if self.child.0.try_wait()?.is_some() {
            return Ok(());
        }
        if let Err(error) = self.child.0.kill() {
            if self.child.0.try_wait()?.is_some() { return Ok(()); }
            return Err(error);
        }
        self.child.0.wait().map(|_| ())
    }

    fn get(&mut self, name: &str) -> io::Result<Value> {
        get_peer(&mut self.ipc, &mut self.serial, &mut self.events, name)
    }
    fn pause(&mut self, on: bool) -> io::Result<bool> {
        pause_peer(&mut self.ipc, &mut self.serial, &mut self.events, on)
    }
    fn truth(&mut self) -> io::Result<PlaybackRead> {
        if self.child.0.try_wait()?.is_some() {
            return Err(denied());
        }
        let read = truth_peer(&mut self.ipc, &mut self.serial, &mut self.events)?;
        if matches!(read, PlaybackRead::State(_)) && self.child.0.try_wait()?.is_some() {
            return Err(denied());
        }
        Ok(read)
    }

    fn set_mixer(&mut self, property: &'static str, value: Value) -> io::Result<bool> {
        set_mixer_peer(&mut self.ipc, &mut self.serial, &mut self.events, property, value)
    }
    fn mixer(&mut self) -> io::Result<PlayerMix> {
        mixer_peer(&mut self.ipc, &mut self.serial, &mut self.events)
    }
    fn seek(&mut self, target: u64, was_paused: bool, live: impl FnOnce(ClockValues) -> bool) -> io::Result<SeekOutcome> {
        seek_peer(&mut self.ipc, &mut self.serial, &mut self.events, target, was_paused, live)
    }
}
fn milliseconds(value:&Value)->Option<u64>{
    let seconds=value.as_f64()?;
    (seconds.is_finite()&&seconds>=0.0&&seconds<=(u64::MAX/1000) as f64)
        .then(||(seconds*1000.0).round() as u64)
}
// Prepare exactly one adjacent entry, while the old player is still
// owned. The opened handle is returned by value, never re-opened by path.
// This generic boundary also permits deterministic fake-handle tests.
struct PreparedSkip<H> {
    idx: usize,
    handle: H,
}
impl<H> PreparedSkip<H> {
    fn handoff<P, N>(self, old: P,
        retire: impl FnOnce(P) -> io::Result<()>,
        start: impl FnOnce(usize, H) -> io::Result<N>,
    ) -> io::Result<N> {
        retire(old)?;
        start(self.idx, self.handle)
    }
}

fn prepare_skip<H>(
    plan: &PlaybackPlan, intent: PlaybackIntent, current_idx: usize, action: Transport,
    live: impl Fn() -> bool, open: impl FnOnce(usize) -> io::Result<H>,
) -> Option<PreparedSkip<H>> {
    let idx = plan.skip_target(intent, current_idx, action)?;
    if !live() { return None; }
    let handle = open(idx).ok()?;
    if !live() { return None; }
    Some(PreparedSkip { idx, handle })
}

struct OutputMonitor {
    since: ClockStamp,
    confirmed: bool,
    paused_for_loss: bool,
}
impl OutputMonitor {
    fn new(now: ClockStamp) -> Self {
        Self { since: now, confirmed: false, paused_for_loss: false }
    }
    fn observe_state(
        &mut self,
        confirmed_output: bool,
        output_absent: bool,
        now: ClockStamp,
        pause_on_loss: impl FnOnce() -> io::Result<bool>,
    ) -> io::Result<()> {
        if confirmed_output {
            self.since = now;
            self.confirmed = true;
            self.paused_for_loss = false;
            return Ok(());
        }
        // Once PipeWire output has been confirmed, device loss pauses the managed
        // player and keeps the session suspended so reconnect preserves queue/mode.
        if output_absent && self.confirmed {
            if !self.paused_for_loss && pause_on_loss()? {
                self.paused_for_loss = true;
            }
            self.since = now;
            return Ok(());
        }
        if !now.within(self.since, Duration::from_secs(4)) {
            return Err(denied());
        }
        Ok(())
    }
}

// Called only after the private peer proved a natural EOF and the source stamp
// was rechecked. A preflight refusal left the old child installed, so this EOF
// is terminal readback for that exact skip, even though no playing clock exists.
fn arbitrate_natural_eof(
    active: &mut Active, token: u64, grant: &Grant, generation: u64, now: ClockStamp,
) -> (bool, Option<SettingChange>) {
    if active.token != token || &active.grant != grant
        || active.latest_generation != Some(generation)
        || active.closed_generation == Some(generation)
    {
        return (false, None);
    }
    if let Some((ticket, rejected_at)) = active.rejected_skip
        && ticket.generation == generation
        && now.fresh_since(rejected_at)
        && now.fresh_since(active.grant_seen_at)
    {
        // retire_ticket checks the exact pending press. This cannot settle a
        // newer press or any startup failure after the child handoff.
        active.retire_ticket(token, grant, ticket);
    }
    active.retire_started_for_eof(token, grant, generation);
    let plan_change = active.take_unstarted_plan_change_for_eof(token, grant, generation, now);
    let defer = active.defer_album_end_for_skip(token, grant, generation, now);
    (defer, plan_change)
}

struct Playing {
    token: u64,
    grant: Grant,
    intent: PlaybackIntent,
    album: Album,
    idx: usize,
    generation: u64,
    player: Player,
    plan: PlaybackPlan,
    mix: PlayerMix,
    output: OutputMonitor,
}
impl Playing {
    fn start(
        s: &Shared,
        token: u64,
        g: &Grant,
        rel: &Path,
        shown: &local::soundtrack::SoundtrackAlbum,
        intent: PlaybackIntent,
    ) -> io::Result<Self> {
        if shown.root_dir != g.root {
            return Err(denied());
        }
        let Album { dir, tracks } = scan(&g.root, || current(s, token))?;
        let (tracks, idx) = presented_queue(tracks, shown, rel, intent)?;
        let album = Album { dir, tracks };
        let plan = PlaybackPlan::new(album.tracks.len());
        Self::select(s, token, g.clone(), album, idx, intent, false, false, plan, PlayerMix::default())
    }
    fn select(
        s: &Shared,
        token: u64,
        grant: Grant,
        album: Album,
        idx: usize,
        intent: PlaybackIntent,
        after_eof: bool,
        start_paused: bool,
        plan: PlaybackPlan,
        mix: PlayerMix,
    ) -> io::Result<Self> {
        let live = || {
            if after_eof {
                s.lock().is_ok_and(|slot| {
                    slot.as_ref().is_some_and(|a| a.album_end_is_current(token, &grant, ClockStamp::now()))
                })
            } else {
                current(s, token)
            }
        };
        if !live() {
            return Err(denied());
        }
        let track = album.tracks.get(idx).ok_or_else(denied)?;
        let f = album.file(&grant.root, track)?;
        let generation = next_id().ok_or_else(denied)?;
        let before_spawn = || album.verify_source(&grant.root, track).is_ok();
        let player = Player::start(f, track.format, s, token, mix, start_paused, live, before_spawn)?;
        Ok(Self {
            token,
            grant,
            intent,
            album,
            idx,
            generation,
            player, plan, mix,
            output: OutputMonitor::new(ClockStamp::now()),
        })
    }
    fn advance(self, s: &Shared) -> io::Result<Option<Self>> {
        let Some(idx) = self.plan.after(self.intent, self.idx) else {
            return Ok(None);
        };
        {
            let mut slot = s.lock().map_err(|_| denied())?;
            if !slot.as_mut().is_some_and(|a| {
                a.latest_generation==Some(self.generation)
                    && a.claim_album_end(self.token, &self.grant, ClockStamp::now())
            }) {
                return Ok(None);
            }
        }
        self.player.retire_for_handoff()?;
        // The outgoing entry and the immediate successor must still belong
        // to this pinned list. select revalidates the next file; no skip/rescan.
        self.album.verify_source(&self.grant.root, &self.album.tracks[self.idx])?;
        Self::select(s, self.token, self.grant, self.album, idx, self.intent, true, false, self.plan, self.mix).map(Some)
    }

    // Paused seek past the last frame under --keep-open=no ends only the old
    // child. Keep the session alive paused on the same track without advancing.
    fn reload_paused_after_seek_eof(self, s: &Shared, ticket: Option<PendingTransport>) -> io::Result<Self> {
        {
            let mut slot = s.lock().map_err(|_| denied())?;
            if !slot.as_mut().is_some_and(|a| {
                a.claim_paused_seek_reload(self.token, &self.grant, self.generation, ticket, ClockStamp::now())
            }) {
                return Err(denied());
            }
        }
        self.player.retire_for_handoff()?;
        self.album.verify_source(&self.grant.root, &self.album.tracks[self.idx])?;
        Self::select(s, self.token, self.grant, self.album, self.idx, self.intent, true, true, self.plan, self.mix)
    }

    fn settings(&self, mix: PlayerMix) -> PlayerSettings {
        PlayerSettings { mix, repeat: self.plan.repeat, shuffle: self.plan.shuffle,
            album: self.intent == PlaybackIntent::Album,
            can_shuffle: self.intent == PlaybackIntent::Album && self.plan.order.len() > 1 }
    }

    fn verify_source(&self) -> io::Result<()> {
        let track = self.album.tracks.get(self.idx).ok_or_else(denied)?;
        self.album.verify_source(&self.grant.root, track)
    }

    fn update(mut self, s: &Shared) -> io::Result<Option<Self>> {
        let truth = self.player.truth()?;
        // An opened decoder may outlive its directory entry. Do not publish
        // its clock under the same path after a rescan, or treat its EOF as
        // permission to advance. The worker retires this generation on error.
        self.verify_source()?;
        let (read, output_absent) = match truth {
            PlaybackRead::State(read) => (read, false),
            PlaybackRead::OutputAbsent => (None, true),
            PlaybackRead::PausedSeekEof => {
                return self.reload_paused_after_seek_eof(s, None).map(Some);
            }
            PlaybackRead::Eof => {
                let now = ClockStamp::now();
                let (defer, plan_change) = {
                    let mut slot = s.lock().map_err(|_| denied())?;
                    slot.as_mut().map_or((false, None), |active| {
                        arbitrate_natural_eof(active, self.token, &self.grant, self.generation, now)
                    })
                };
                if let Some(change) = plan_change {
                    apply_plan_setting(&mut self.plan, self.intent, self.idx, change);
                }
                if defer {
                    // The original command is already queued. Let the same
                    // worker consume it normally; do not send or retarget it.
                    return Ok(Some(self));
                }
                return self.advance(s);
            }
        };
        self.output.observe_state(read.is_some(), output_absent, ClockStamp::now(), || {
            self.player.pause(true)
        })?;
        let mut v = s.lock().map_err(|_| denied())?;
        let a = v
            .as_mut()
            .filter(|a| a.token == self.token)
            .ok_or_else(denied)?;
        let (can_next, can_previous) = self.plan.skip_availability(self.intent, self.idx)
            .ok_or_else(denied)?;
        let view = read.map(|(paused,_,_)| Snapshot {
            app_id: self.grant.app_id,
            title: self.album.tracks[self.idx].title.clone(),
            paused,
            can_next,
            can_previous,
            generation: self.generation,
        });
        let seen = ClockStamp::now();
        if !a.worker_clock_readback(self.token,&self.grant,self.generation,view,
            &self.album.tracks[self.idx].rel,read.map(|(_,values,_)|values),seen) {
            return Err(denied());
        }
        if let Some((_,_,mix)) = read {
            self.mix = mix;
            a.worker_settings_readback(self.token, &self.grant, self.generation, self.settings(mix), seen);
        } else {
            a.note_output_unknown(self.token, &self.grant, self.generation, seen);
        }
        Ok(Some(self))
    }
    fn cmd(self, s: &Shared, queued: PendingTransport) -> io::Result<Self> {
        let mut this = self;
        let action = queued.action;
        if queued.generation != this.generation {
            return Ok(this);
        }
        this.verify_source()?;
        let (ticket,was_paused) = {
            let mut slot = s.lock().map_err(|_| denied())?;
            let a = slot
                .as_mut()
                .filter(|a| a.token == this.token && a.grant == this.grant)
                .ok_or_else(denied)?;
            let Some(ticket) = a.consume_pending(queued, ClockStamp::now()) else {
                return Ok(this);
            };
            let was_paused=a.view.as_ref().is_some_and(|(view,_)|view.paused);
            // Keep the worker's raw pause state until readback. The public
            // snapshot is already hidden; switching tracks also retires the raw proof.
            if matches!(action, Transport::Next | Transport::Previous) {
                a.view = None;
                a.clock=None;
            }
            (ticket,was_paused)
        };
        match action {
            Transport::Pause | Transport::Resume => {
                // A matched negative reply proves refusal, not loss of the
                // pinned peer. Keep the ticket pending for independent same-
                // track readback; a broken/malformed peer still retires.
                if !s.lock().is_ok_and(|mut slot| slot.as_mut().is_some_and(|a| {
                    a.transport_write_current(this.token, &this.grant, ticket, ClockStamp::now())
                })) {
                    return Ok(this);
                }
                let accepted = this.player.pause(action == Transport::Pause)?;
                if !accepted {
                    let mut slot = s.lock().map_err(|_| denied())?;
                    let matching = slot.as_mut().is_some_and(|a| {
                        a.reject_toggle(this.token, &this.grant, ticket, ClockStamp::now())
                    });
                    if !matching { return Err(denied()); }
                }
                Ok(this)
            }
            Transport::Next | Transport::Previous => this.skip(s,ticket,was_paused),
            Transport::Player(change) => {
                // Re-read the pinned child and output, then recheck the exact pending
                // command and original grant. A queue receipt cannot change a mode.
                let repeat = this.plan.repeat;
                let shuffle = this.plan.shuffle;
                let album_mode = this.intent == PlaybackIntent::Album;
                let can_shuffle = album_mode && this.plan.order.len() > 1;
                let end = {
                    let track = this.album.tracks.get(this.idx).ok_or_else(denied)?;
                    let Player { child, ipc, serial, events } = &mut this.player;
                    if child.0.try_wait()?.is_some() {
                        return Err(denied());
                    }
                    apply_player_setting_peer(
                        ipc,
                        serial,
                        events,
                        change,
                        &mut this.plan,
                        this.intent,
                        this.idx,
                        |mix| PlayerSettings { mix, repeat, shuffle, album: album_mode, can_shuffle },
                        || {
                            if child.0.try_wait()?.is_some() {
                                return Err(denied());
                            }
                            this.album.verify_source(&this.grant.root, track)?;
                            Ok(s.lock().is_ok_and(|mut slot| slot.as_mut().is_some_and(|a| {
                                a.transport_write_current(this.token, &this.grant, ticket, ClockStamp::now())
                            })))
                        },
                    )?
                };
                match end {
                    PlaybackEnd::Eof => {
                        let mut slot = s.lock().map_err(|_| denied())?;
                        if let Some(a) = slot.as_mut() {
                            a.retire_ticket(this.token, &this.grant, ticket);
                        }
                        Ok(this)
                    }
                    PlaybackEnd::PausedSeekEof => this.reload_paused_after_seek_eof(s, Some(ticket)),
                    PlaybackEnd::None => Ok(this),
                }
            }
            Transport::Seek(target) | Transport::QamScrub { target_ms: target, .. } => {
                let token = this.token;
                let outcome = {
                    let grant = &this.grant;
                    let album = &this.album;
                    let track = album.tracks.get(this.idx).ok_or_else(denied)?;
                    this.player.seek(target, was_paused, |clock| {
                        album.verify_source(&grant.root, track).is_ok()
                            && s.lock().is_ok_and(|mut slot| slot.as_mut().is_some_and(|a| {
                                a.seek_preflight_current(token, grant, ticket, clock, ClockStamp::now())
                            }))
                    })?
                };
                match outcome {
                    SeekOutcome::Accepted(origin) => {
                        let mut slot = s.lock().map_err(|_| denied())?;
                        if let Some(a) = slot.as_mut() {
                            a.note_seek_accepted(token, &this.grant, ticket, origin);
                        }
                        Ok(this)
                    }
                    SeekOutcome::Eof => {
                        let mut slot = s.lock().map_err(|_| denied())?;
                        if let Some(a) = slot.as_mut() {
                            a.retire_ticket(token, &this.grant, ticket);
                        }
                        Ok(this)
                    }
                    SeekOutcome::PausedEof => this.reload_paused_after_seek_eof(s, Some(ticket)),
                    SeekOutcome::NotAccepted => Ok(this),
                }
            }
            Transport::Stop => Err(denied()),
        }
    }

    fn skip(self,s:&Shared,ticket:PendingTransport,was_paused:bool)->io::Result<Self>{
        let token = self.token;
        let preflight_live = || s.lock().is_ok_and(|slot| slot.as_ref().is_some_and(|a| {
            a.skip_preflight_current(token, &self.grant, ticket, ClockStamp::now())
        }));
        if self.plan.rank(self.idx).is_none() { return Err(denied()); }
        let prepared = prepare_skip(&self.plan, self.intent, self.idx, ticket.action,
            &preflight_live, |idx| {
                let track = self.album.tracks.get(idx).ok_or_else(denied)?;
                self.album.file(&self.grant.root, track)
            });
        self.verify_source()?;
        let prepared = prepared.filter(|p| {
            // The same readable descriptor must still have the frozen identity.
            p.handle.metadata().is_ok_and(|m| m.is_file()
                && stamp(&m) == self.album.tracks[p.idx].stamp)
                && preflight_live()
        });
        let next = prepared.and_then(|p| next_id().map(|generation| (p, generation)));
        let Some((prepared, generation)) = next.filter(|_| preflight_live()) else {
            // No new child has been admitted; leave the old child alone.
            // A fresh peer readback will release only this exact refused action.
            let mut slot = s.lock().map_err(|_| denied())?;
            let retained = slot.as_mut().is_some_and(|a|
                a.reject_skip_preflight(token, &self.grant, ticket, ClockStamp::now()));
            drop(slot);
            return if retained { Ok(self) } else { Err(denied()) };
        };
        // Irreversible handoff. The old child is killed/reaped before the
        // new player can start. The preflight descriptor is moved exactly once.
        let Self { token, grant, intent, album, player, plan, mix, .. } = self;
        let idx = prepared.idx;
        let player = prepared.handoff(player, Player::retire_for_handoff, |idx, handle| {
            let mut slot = s.lock().map_err(|_| denied())?;
            if !slot.as_mut().is_some_and(|a| {
                a.skip_preflight_current(token, &grant, ticket, ClockStamp::now())
                    && a.close_readback(ticket.generation)
            }) {
                return Err(denied());
            }
            drop(slot);
            let track = album.tracks.get(idx).ok_or_else(denied)?;
            if !handle.metadata().is_ok_and(|m| m.is_file() && stamp(&m) == track.stamp) {
                return Err(denied()); // Post-handoff failure; never revive old evidence.
            }
            let before_spawn = || album.verify_source(&grant.root, track).is_ok()
                && s.lock().is_ok_and(|slot| slot.as_ref().is_some_and(|a|
                    a.skip_preflight_current(token, &grant, ticket, ClockStamp::now())));
            let live = || s.lock().is_ok_and(|slot| slot.as_ref().is_some_and(|a|
                a.skip_startup_current(token, &grant, ticket, ClockStamp::now())));
            Player::start(handle, track.format, s, token, mix, was_paused, live, before_spawn)
        })?;
        Ok(Self {
            token, grant, intent, album, idx, generation, player, plan, mix,
            output: OutputMonitor::new(ClockStamp::now()),
        })
    }
}
pub(super) fn run(s: Shared, rx: Receiver<Request>) {
    let mut playing: Option<Playing> = None;
    loop {
        if playing.as_ref().is_some_and(|p| !current(&s, p.token)) {
            playing = None;
        }
        let req = if playing.is_some() {
            rx.recv_timeout(Duration::from_millis(120))
        } else {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match req {
            Ok(Request::Play(t, g, rel, shown, intent)) if current(&s, t) => {
                drop(playing.take());
                match Playing::start(&s, t, &g, &rel, &shown, intent) {
                    Ok(p) => playing = Some(p),
                    Err(_) => retire(&s, t),
                }
            }
            Ok(Request::Command(t, ticket))
                if playing.as_ref().is_some_and(|p| p.token == t) && current(&s, t) =>
            {
                if let Some(p) = playing.take() {
                    match p.cmd(&s, ticket) {
                        Ok(p) => playing = Some(p),
                        Err(_) => retire(&s, t),
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
            _ => {}
        }
        if let Some(p) = playing.take() {
            let token = p.token;
            if current(&s, token)
                && let Ok(Some(next)) = p.update(&s)
            {
                playing = Some(next);
            } else {
                retire(&s, token);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m46u_replacement_peer_owns_seek_clock_and_eof_at_album_tail() {
        struct MetadataPeer {
            replies: io::Cursor<Vec<u8>>,
            requests: Vec<u8>,
        }
        impl Read for MetadataPeer {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.replies.read(buf)
            }
        }
        impl Write for MetadataPeer {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.requests.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let peer = |rows: &[Value]| {
            let replies = rows
                .iter()
                .map(|row| row.to_string() + "\n")
                .collect::<String>();
            BufReader::new(MetadataPeer {
                replies: io::Cursor::new(replies.into_bytes()),
                requests: Vec::new(),
            })
        };
        let reply = |request_id, data: Value| {
            json!({"request_id": request_id, "error": "success", "data": data})
        };
        let start = |id| json!({"event": "start-file", "playlist_entry_id": id});
        let eof = |id| json!({"event": "end-file", "playlist_entry_id": id, "reason": "eof"});
        let writes = |ipc: &BufReader<MetadataPeer>| {
            std::str::from_utf8(&ipc.get_ref().requests)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap()["command"].clone())
                .collect::<Vec<_>>()
        };

        // The first track has a real authenticated EOF. A manual/automatic
        // handoff must give the successor independent request and EOF state.
        let mut previous = PlaybackEvents::default();
        previous.observe(&start(7), ClockStamp::now());
        previous.note_readback(Some(false), ClockStamp::now());
        previous.observe(&eof(7), ClockStamp::now());
        let plan = PlaybackPlan::new(2);
        assert!(matches!(previous.end_state(ClockStamp::now()), Ok(PlaybackEnd::Eof)));
        assert_eq!(plan.after(PlaybackIntent::Album, 0), Some(1));

        // This reaches the real pause -> seek preflight -> readback path.
        // During duration polling a duplicate old request number arrives,
        // followed by the successor's exact short or missing duration.
        let retire = |duration: Value, target| {
            let mut current = PlaybackEvents::default();
            let mut serial = 0;
            let output = json!({"format": "s16", "samplerate": 48_000, "channel-count": 2});
            let mut ipc = peer(&[
                start(8),
                reply(1, Value::Null),
                reply(2, json!(2.0)),
                reply(2, json!(120.0)),
                reply(3, duration.clone()),
                reply(4, json!(true)),
                reply(5, json!("fd://0")),
                reply(6, json!("pipewire")),
                reply(7, output),
                reply(8, json!(true)),
                reply(9, json!(2.0)),
                reply(10, duration),
                reply(11, json!(true)),
                reply(12, json!(40.0)),
                reply(13, json!(false)),
                // Even a late end event for the old entry on the *current*
                // connection is never a valid EOF or a paused recovery.
                eof(7),
                reply(14, Value::Null),
            ]);
            assert!(pause_peer(&mut ipc, &mut serial, &mut current, true).unwrap());
            assert_eq!(
                seek_peer(&mut ipc, &mut serial, &mut current, target, true, |_| {
                    panic!("a retired or out-of-bounds clock must not reach live seek admission")
                })
                .unwrap(),
                SeekOutcome::NotAccepted
            );
            assert!(current.paused_seek_at.is_none());
            let PlaybackRead::State(Some((true, values, _))) =
                truth_peer(&mut ipc, &mut serial, &mut current).unwrap()
            else {
                panic!("recover only the current peer's independently confirmed pause");
            };
            assert!(!values.admits(target));
            assert!(truth_peer(&mut ipc, &mut serial, &mut current).is_err());
            let commands = writes(&ipc);
            assert_eq!(commands[0], json!(["set_property", "pause", true]));
            assert_eq!(
                &commands[1..4],
                &[
                    json!(["get_property", "time-pos"]),
                    json!(["get_property", "duration"]),
                    json!(["get_property", "seekable"]),
                ]
            );
            assert!(!commands.iter().any(|command| command[0] == "seek"));
        };
        retire(json!(10.0), 10_000); // The exact exclusive upper bound.
        retire(json!(0.0), 1); // Empty clock cannot arm seek or reload.
        retire(Value::Null, 1); // Unknown clock is not a playable duration.

        // An in-range press still reaches the same successor, and the
        // matching paused end may reload that entry, never advance.
        let mut current = PlaybackEvents::default();
        let mut serial = 0;
        let mut ipc = peer(&[
            start(8),
            reply(1, Value::Null),
            reply(2, json!(2.0)),
            reply(3, json!(10.0)),
            reply(4, json!(true)),
            eof(8),
            reply(5, Value::Null),
        ]);
        assert!(pause_peer(&mut ipc, &mut serial, &mut current, true).unwrap());
        assert_eq!(
            seek_peer(&mut ipc, &mut serial, &mut current, 9_999, true, |_| true).unwrap(),
            SeekOutcome::PausedEof
        );
        assert_eq!(writes(&ipc).last(), Some(&json!(["seek", 9.999, "absolute+exact"])));
        assert!(matches!(current.end_state(ClockStamp::now()), Ok(PlaybackEnd::PausedSeekEof)));
        assert_eq!(plan.after(PlaybackIntent::Album, 1), None);
        assert_eq!(PlaybackPlan::new(0).after(PlaybackIntent::Album, 0), None);
    }


    #[test]
    fn w53_soundtrack_source_is_exact_disc_path_and_stamp_after_rescan() {
        // Synthetic metadata only: no paths are opened and there is no player.
        let current = Track {
            rel: "Disc 2/01.flac".into(),
            title: "Overture".into(),
            format: "flac",
            stamp: Stamp(1, 21, 42, 7, 8),
        };
        let other_disc = Track {
            rel: "Disc 1/01.flac".into(),
            title: current.title.clone(),
            format: current.format,
            stamp: Stamp(1, 11, 42, 7, 8),
        };
        let probe = |observed: Option<(u64, bool, Stamp)>| {
            validate_entry(&current, |path| {
                assert_eq!(path, Path::new("Disc 2/01.flac"));
                assert_ne!(path, other_disc.rel.as_path());
                observed.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            })
        };
        assert_eq!(probe(Some((21, true, current.stamp))).unwrap(), 21);
        // A missing entry cannot fall back to the identically titled first disc.
        assert_eq!(probe(None).unwrap_err().kind(), io::ErrorKind::NotFound);
        for (regular, observed) in [
            (true, other_disc.stamp),
            (true, Stamp(1, 22, 42, 7, 8)), // same path and length, new inode
            (true, Stamp(2, 21, 42, 7, 8)), // same inode number, different device
            (true, Stamp(1, 21, 42, 7, 9)), // same inode and length, modified
            (true, Stamp(1, 21, 0, 7, 8)),
            (false, current.stamp),
        ] {
            assert_eq!(
                probe(Some((21, regular, observed))).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        assert_eq!(probe(Some((21, true, current.stamp))).unwrap(), 21);
    }

    #[test]
    fn m29j_pause_peer_distinguishes_refusal_io_and_unproven_eof() {
        struct FakePeer { replies: io::Cursor<Vec<u8>>, requests: Vec<u8>, write_fails: bool }
        impl Read for FakePeer {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> { self.replies.read(buf) }
        }
        impl Write for FakePeer {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.write_fails { return Err(io::ErrorKind::BrokenPipe.into()); }
                self.requests.extend_from_slice(buf); Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let peer = |reply: &str, write_fails| BufReader::new(FakePeer {
            replies: io::Cursor::new(reply.as_bytes().to_vec()), requests: Vec::new(), write_fails,
        });
        for on in [true, false] {
            let mut ipc = peer("{\"request_id\":99,\"error\":\"success\"}\n{\"request_id\":1,\"error\":\"property error\"}\n{\"request_id\":2,\"error\":\"success\",\"data\":false}\n", false);
            let mut serial = 0;
            let mut events = PlaybackEvents::default();
            events.note_readback(Some(false), ClockStamp::now());
            assert!(!pause_peer(&mut ipc, &mut serial, &mut events, on).unwrap());
            assert!(events.playing_at.is_none() && !events.end().unwrap());
            assert_eq!(rpc_exchange(&mut ipc, &mut serial, &mut events, json!(["get_property", "pause"])).unwrap(),
                Some(json!(false)));
            assert_eq!(serial, 2);
            let writes = String::from_utf8(ipc.get_ref().requests.clone()).unwrap();
            assert_eq!(writes.lines().count(), 2, "no replay");
        }
        for (reply, write_fails) in [
            ("", false), ("", true), ("{\"request_id\":1}\n", false),
            ("{\"request_id\":2,\"error\":\"success\"}\n", false),
        ] {
            let mut ipc = peer(reply, write_fails);
            assert!(pause_peer(&mut ipc, &mut 0, &mut PlaybackEvents::default(), true).is_err());
        }
        let mut ipc = peer("{\"event\":\"end-file\",\"playlist_entry_id\":7,\"reason\":\"eof\"}\n{\"request_id\":1,\"error\":\"property error\"}\n", false);
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(false), ClockStamp::now());
        assert!(!pause_peer(&mut ipc, &mut 0, &mut events, false).unwrap());
        assert!(events.end().is_err(), "unconfirmed playback must not advance on EOF");
    }

    #[test]
    fn w52_soundtrack_eof_freshness_uses_virtual_boottime_and_real_entry(){
        let start=Instant::now();
        let stamp=|mono_ms,boot_ms|ClockStamp{mono:start+Duration::from_millis(mono_ms),boot:Some(Duration::from_millis(boot_ms))};
        let entry=json!({"event":"start-file","playlist_entry_id":7});
        let eof=json!({"event":"end-file","playlist_entry_id":7,"reason":"eof"});
        let mut events=PlaybackEvents::default();
        events.observe(&entry,stamp(0,1000));
        events.note_readback(Some(false),stamp(10,1010));
        events.observe(&eof,stamp(20,120_000));
        assert!(events.end_current(stamp(20,120_000)).is_err(),"stale pre-suspend output cannot advance");
        let mut events=PlaybackEvents::default();
        events.observe(&entry,stamp(0,1000));
        events.note_readback(Some(false),stamp(10,1010));
        events.observe(&eof,stamp(20,1020));
        assert!(matches!(events.end_current(stamp(30,1030)),Ok(true)));
        assert!(events.end_current(stamp(30,120_000)).is_err(),"latched completion also expires");
        assert_eq!(milliseconds(&json!(12.345)),Some(12345));
        assert_eq!(milliseconds(&json!(-1)),None);
        assert_eq!(milliseconds(&Value::Null),None);
    }
    #[test]
    fn w52_manual_skip_preflights_exact_adjacent_handle_before_handoff() {
        use std::cell::{Cell, RefCell};
        // A non-copy fake handle; no file, media, process or actual decoder.
        struct Handle(u32);
        struct Old<'a>(&'a RefCell<Vec<&'static str>>);
        impl Drop for Old<'_> {
            fn drop(&mut self) { self.0.borrow_mut().push("old dropped"); }
        }
        for (action, index, expected) in [
            (Transport::Next, 0, 1), (Transport::Previous, 2, 1),
        ] {
            let log = RefCell::new(Vec::new());
            let old = Old(&log);
            let prepared = prepare_skip(&PlaybackPlan::new(3), PlaybackIntent::Album, index, action, || true, |target| {
                assert_eq!(target, expected);
                log.borrow_mut().push("opened");
                Ok(Handle(42))
            }).unwrap();
            assert_eq!(&*log.borrow(), &["opened"]);
            let returned = prepared.handoff(old, |old| {
                drop(old);
                Ok(())
            }, |idx, handle| {
                assert_eq!(idx, expected);
                assert_eq!(&*log.borrow(), &["opened", "old dropped"]);
                log.borrow_mut().push("new start");
                Ok(handle)
            }).unwrap();
            assert_eq!(returned.0, 42);
            assert_eq!(&*log.borrow(), &["opened", "old dropped", "new start"]);
        }
        // A failed open, mismatching identity, permission denial, or temporal
        // revocation must never consume the old player or open another file.
        for failure in [io::ErrorKind::NotFound, io::ErrorKind::InvalidData, io::ErrorKind::PermissionDenied] {
            let log = RefCell::new(Vec::new());
            let old = Old(&log);
            let out = prepare_skip::<Handle>(&PlaybackPlan::new(2), PlaybackIntent::Album, 0, Transport::Next, || true, |_| {
                log.borrow_mut().push("opened");
                Err(io::Error::from(failure))
            });
            assert!(out.is_none());
            assert_eq!(&*log.borrow(), &["opened"]);
            drop(old);
        }
        for (index, len, action) in [
            (0, 2, Transport::Previous), (1, 2, Transport::Next),
            (usize::MAX, 2, Transport::Next), (0, 0, Transport::Next),
            (0, 2, Transport::Pause),
        ] {
            assert!(prepare_skip::<Handle>(&PlaybackPlan::new(len), PlaybackIntent::Album, index, action, || true, |_| panic!("invalid neighbour opened")).is_none());
        }
        let allowed = Cell::new(true);
        let opens = Cell::new(0);
        assert!(prepare_skip(&PlaybackPlan::new(3), PlaybackIntent::Album, 1, Transport::Next, || allowed.get(), |_| {
            opens.set(opens.get() + 1);
            allowed.set(false); // expiry or revoke during the preflight
            Ok(Handle(11))
        }).is_none());
        assert_eq!(opens.get(), 1);
        assert!(prepare_skip::<Handle>(&PlaybackPlan::new(3), PlaybackIntent::Album, 1, Transport::Next, || false, |_| panic!("stale action opened")).is_none());
    }

    #[test]
    fn m29v_repeat_all_album_wrap_preflights_exact_frozen_handle() {
        use std::cell::{Cell, RefCell};

        struct Handle(usize);
        let mut plan = PlaybackPlan::new(3);
        plan.set_shuffle(1, true, |idx| (3 - idx) as u64);
        assert_eq!(plan.order, [1, 2, 0]); // Ranks differ from the frozen indices.
        plan.repeat = RepeatMode::All;

        for (action, index, expected) in [
            (Transport::Next, 0, 1), (Transport::Previous, 1, 0),
        ] {
            let log = RefCell::new(Vec::new());
            let prepared = prepare_skip(&plan, PlaybackIntent::Album, index, action, || true, |target| {
                assert_eq!(target, expected);
                log.borrow_mut().push("opened");
                Ok(Handle(target))
            }).unwrap();
            assert_eq!(prepared.idx, expected);
            assert_eq!(prepared.handoff((), |_| {
                assert_eq!(&*log.borrow(), &["opened"]);
                log.borrow_mut().push("retired");
                Ok(())
            }, |target, handle| {
                assert_eq!(&*log.borrow(), &["opened", "retired"]);
                assert_eq!((target, handle.0), (expected, expected));
                Ok(target)
            }).unwrap(), expected);

            assert!(prepare_skip::<Handle>(&plan, PlaybackIntent::Album, index, action,
                || false, |_| panic!("expired wrap opened a handle")).is_none());
            let live = Cell::new(true);
            let opens = Cell::new(0);
            assert!(prepare_skip(&plan, PlaybackIntent::Album, index, action, || live.get(), |target| {
                assert_eq!(target, expected);
                opens.set(opens.get() + 1);
                live.set(false);
                Ok(Handle(target))
            }).is_none());
            assert_eq!(opens.get(), 1);
            assert!(prepare_skip::<Handle>(&plan, PlaybackIntent::Album, index, action, || true, |target| {
                assert_eq!(target, expected);
                Err(denied()) // The captured source no longer has the frozen identity.
            }).is_none());
            assert!(prepare_skip::<Handle>(&plan, PlaybackIntent::Single, index, action,
                || true, |_| panic!("single track transport wrapped")).is_none());
        }
    }

    #[test]
    fn w52_skip_preflight_post_handoff_start_failure_does_not_revive_old() {
        use std::cell::Cell;
        struct Old<'a>(&'a Cell<bool>);
        impl Drop for Old<'_> {
            fn drop(&mut self) { self.0.set(true); }
        }
        let stopped = Cell::new(false);
        let ready = prepare_skip(&PlaybackPlan::new(2), PlaybackIntent::Album, 0, Transport::Next, || true, |_| Ok(9u64)).unwrap();
        let outcome = ready.handoff(Old(&stopped), |old| {
            drop(old);
            Ok(())
        }, |idx, handle| -> io::Result<()> {
            assert_eq!((idx, handle), (1, 9));
            assert!(stopped.get());
            Err(denied())
        });
        assert!(outcome.is_err());
        assert!(stopped.get());
        stopped.set(false);
        let ready = prepare_skip(&PlaybackPlan::new(2), PlaybackIntent::Album, 0, Transport::Next, || true, |_| Ok(9u64)).unwrap();
        let not_reaped = ready.handoff(Old(&stopped), |old| {
            drop(old); // Cleanup attempted, but no positive termination proof.
            Err(denied())
        }, |_, _| -> io::Result<()> { panic!("replacement started without reaping old child") });
        assert!(not_reaped.is_err());
    }

    #[test]
    fn w52_queue_preserves_displayed_discs_formats_and_exact_selected_file() {
        use local::soundtrack::{AudioFormat, SoundtrackAlbum, SoundtrackTrack};
        let root = Path::new("/fixture");
        let paths = ["Disc 1/01.flac", "Disc 1/02.flac", "Disc 2/01.flac", "01.mp3"];
        let mut shown = SoundtrackAlbum {
            root_dir: root.into(),
            tracks: paths.iter().map(|name| SoundtrackTrack {
                path: root.join(name), relative_path: (*name).into(), title: "Fixture".into(),
                format: AudioFormat::from_path(Path::new(name)).unwrap(),
                disc_number: None, track_number: None, size_bytes: 42,
            }).collect(),
        };
        let scan_rows = || ["01.mp3", "Disc 2/01.flac", "new.wav", "Disc 1/01.flac"]
            .into_iter().map(|name| Track {
                rel: name.into(), title: "Fixture".into(), format: format(Path::new(name)).unwrap(),
                stamp: Stamp(1, 2, 42, 3, 4),
            }).collect::<Vec<_>>();
        let (queue, selected) = presented_queue(scan_rows(), &shown, Path::new(paths[2]), PlaybackIntent::Single).unwrap();
        assert_eq!(selected, 1);
        assert_eq!(queue.iter().map(|t| t.rel.as_path()).collect::<Vec<_>>(),
            [Path::new(paths[0]), Path::new(paths[2]), Path::new(paths[3])]);
        assert!(presented_queue(scan_rows(), &shown, Path::new(paths[1]), PlaybackIntent::Single).is_err());
        assert!(presented_queue(scan_rows(), &shown, Path::new("new.wav"), PlaybackIntent::Single).is_err());
        assert!(presented_queue(scan_rows(), &shown, Path::new(paths[2]), PlaybackIntent::Album).is_err());
        shown.tracks.remove(1); // New painted list contains only the three present rows.
        let (ordered, idx) = presented_queue(
            scan_rows(), &shown, Path::new(paths[0]), PlaybackIntent::Album,
        ).unwrap();
        assert_eq!(idx, 0);
        assert_eq!(ordered.iter().map(|t| t.rel.as_path()).collect::<Vec<_>>(),
            [Path::new(paths[0]), Path::new(paths[2]), Path::new(paths[3])]);
        shown.tracks[1].size_bytes += 1;
        assert!(presented_queue(scan_rows(), &shown, Path::new(paths[2]), PlaybackIntent::Single).is_err());
    }

    #[test]
    fn w52_private_peer_eof_requires_current_entry_and_recent_unpaused_output() {
        let now = Instant::now();
        let start = json!({"event":"start-file","playlist_entry_id":7});
        let eof = json!({"event":"end-file","playlist_entry_id":7,"reason":"eof"});
        let ready = || {
            let mut e = PlaybackEvents::default();
            e.observe(&start, now);
            e.note_readback(Some(false), now);
            e
        };
        let mut e = ready();
        e.note_readback(None, now);
        e.observe(&eof, now + FRESH);
        assert!(matches!(e.end(), Ok(true)));
        e.observe(&eof, now + FRESH);
        assert!(e.end().is_err());
        let mut e = ready();
        e.observe(&eof, now + FRESH + Duration::from_millis(1));
        assert!(e.end().is_err());
        let mut e = ready();
        e.note_readback(Some(true), now);
        e.observe(&eof, now);
        assert!(e.end().is_err());
        let mut e = PlaybackEvents::default();
        e.observe(&start, now);
        e.observe(&eof, now);
        assert!(e.end().is_err());
        let mut e = PlaybackEvents::default(); // No entry authenticated on this new peer.
        e.note_readback(Some(false), now);
        e.observe(&eof, now);
        assert!(e.end().is_err());
        for rejected in [
            json!({"event":"end-file","reason":"eof"}),
            json!({"event":"end-file","playlist_entry_id":6,"reason":"eof"}),
            json!({"event":"end-file","playlist_entry_id":7,"reason":"error"}),
            json!({"event":"end-file","playlist_entry_id":7,"reason":"stop"}),
            json!({"event":"end-file","playlist_entry_id":7,"reason":"quit"}),
            json!({"event":"end-file","playlist_entry_id":7,"reason":"redirect"}),
            json!({"event":"end-file","playlist_entry_id":7,"reason":"eof","file_error":"decode"}),
            json!({"event":"shutdown"}),
            json!({"event":"queue-overflow"}),
            start.clone(), // unexpected second file start
        ] {
            let mut e = ready();
            e.observe(&rejected, now);
            assert!(e.end().is_err(), "{rejected}");
        }
        let mut e = ready();
        e.observe(&json!({"request_id":2,"event":"end-file","playlist_entry_id":7,"reason":"eof"}), now);
        assert!(matches!(e.end(), Ok(false))); // Reply-looking fields are not events.
    }

    #[test]
    fn w52_playlist_readback_can_bind_existing_fd_entry_but_not_another_peer_or_list() {
        let now = Instant::now();
        let row = json!({"filename":"fd://0","current":true,"id":17});
        let eof = json!({"event":"end-file","playlist_entry_id":17,"reason":"eof"});
        let mut e = PlaybackEvents::default();
        e.bind_playlist(&json!([row.clone()]));
        e.observe(&json!({"event":"start-file","playlist_entry_id":17}), now);
        e.note_readback(Some(false), now);
        e.observe(&eof, now);
        assert!(matches!(e.end(), Ok(true)));
        for list in [
            json!([row.clone(), row]),
            json!([{"filename":"different","current":true,"id":17}]),
            json!([{"filename":"fd://0","current":false,"id":17}]),
            json!([{"filename":"fd://0","current":true,"id":0}]),
        ] {
            let mut e = PlaybackEvents::default();
            e.bind_playlist(&list);
            e.note_readback(Some(false), now);
            e.observe(&eof, now);
            assert!(e.end().is_err(), "{list}");
        }
    }

    #[test]
    fn w44_local_album_order_and_media_only_format() {
        assert_eq!(
            natural(b"disc2/t09", b"disc10/t1"),
            std::cmp::Ordering::Less
        );
        assert_eq!(format(Path::new("silent.m4a")), Some("mov"));
        assert_eq!(format(Path::new("playlist.m3u")), None);
    }
    #[test]
    fn w44_absent_audio_output_is_not_playback() {
        assert!(!audio_output(&Value::Null));
        assert!(!audio_output(&json!({})));
        assert!(!audio_output(
            &json!({"format":"s16","samplerate":0,"channels":"stereo"})
        ));
        assert!(audio_output(
            &json!({"format":"s16","samplerate":48000,"channel-count":2})
        ));
    }
    #[test]
    fn w44_pinned_selection_rejects_link_or_replaced_file() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let album = tmp.path().join("fixture");
        fs::create_dir(&album).unwrap();
        let track = album.join("empty.wav");
        // These are generic sentinel bytes, not playable audio.
        fs::write(&track, b"sentinel").unwrap();
        let a = scan(&album, || true).unwrap();
        assert_eq!(a.tracks.len(), 1);
        assert!(a.file(&album, &a.tracks[0]).is_ok());
        assert!(a.current_root(tmp.path()).is_err());
        let moved = album.join("old-data");
        fs::rename(&track, &moved).unwrap();
        symlink(&moved, &track).unwrap();
        assert!(a.file(&album, &a.tracks[0]).is_err());
        fs::remove_file(&track).unwrap();
        fs::write(&track, b"other").unwrap();
        assert!(a.file(&album, &a.tracks[0]).is_err());
    }

    #[test]
    fn m30zb_seek_and_player_eof_race_and_paused_end_seek() {
        struct FakePeer {
            replies: io::Cursor<Vec<u8>>,
            requests: Vec<u8>,
        }
        impl Read for FakePeer {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.replies.read(buf)
            }
        }
        impl Write for FakePeer {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.requests.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let peer = |lines: &[&str]| {
            let mut body = lines.join("\n");
            if !body.is_empty() {
                body.push('\n');
            }
            BufReader::new(FakePeer {
                replies: io::Cursor::new(body.into_bytes()),
                requests: Vec::new(),
            })
        };
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let path = Path::new("disc-1/track.flac");
        let make_active = |paused| {
            let mut active = Active::new(grant.clone(), 5);
            let now = active.grant_seen_at;
            let view = Snapshot {
                app_id: 4, title: "Fixture".into(), paused,
                can_next: true, can_previous: true, generation: 6,
            };
            let values = ClockValues::new(Some(59_500), Some(60_000), true);
            assert!(active.worker_clock_readback(5, &grant, 6, Some(view), path, Some(values), now));
            let settings = PlayerSettings {
                mix: PlayerMix { volume: Some(40), muted: Some(false) },
                repeat: RepeatMode::Off,
                shuffle: false,
                album: true,
                can_shuffle: true,
            };
            assert!(active.worker_settings_readback(5, &grant, 6, settings, now));
            active
        };
        let start_ticket = |active: &mut Active, action: Transport| {
            let now = active.grant_seen_at;
            active.pending = Some(PendingTransport {
                generation: 6, action, queued_at: now, started_at: None,
            });
            assert!(active.begin_pending_at(6, action, now));
            active.pending.unwrap()
        };
        let readback_lines = |base: u64, paused: bool| {
            [
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":\"fd://0\"}}", base + 1),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":\"pipewire\"}}", base + 2),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":{{\"format\":\"s16\",\"samplerate\":48000,\"channel-count\":2}}}}", base + 3),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":{paused}}}", base + 4),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":59.5}}", base + 5),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":60.0}}", base + 6),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":true}}", base + 7),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":40.0}}", base + 8),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":false}}", base + 9),
            ]
        };
        let eof_event = "{\"event\":\"end-file\",\"playlist_entry_id\":7,\"reason\":\"eof\"}";

        // 1a. Transport::Player hits natural EOF during truth_peer: retires ticket so advance claims EOF.
        let mut active = make_active(false);
        let ticket = start_ticket(&mut active, Transport::Player(SettingChange::Repeat { from: RepeatMode::Off }));
        let mut ipc = peer(&[
            eof_event,
            "{\"request_id\":1,\"error\":\"property unavailable\"}",
        ]);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(false), ClockStamp::now());
        let mut plan = PlaybackPlan::new(2);
        let end = apply_player_setting_peer(
            &mut ipc, &mut serial, &mut events,
            SettingChange::Repeat { from: RepeatMode::Off },
            &mut plan, PlaybackIntent::Album, 0,
            |mix| PlayerSettings { mix, repeat: RepeatMode::Off, shuffle: false, album: true, can_shuffle: true },
            || Ok(true),
        ).unwrap();
        assert_eq!(end, PlaybackEnd::Eof);
        assert_eq!(plan.repeat, RepeatMode::Off);
        assert!(!String::from_utf8_lossy(&ipc.get_ref().requests).contains("set_property"));
        assert!(active.retire_ticket(5, &grant, ticket));
        assert!(active.claim_album_end(5, &grant, ClockStamp::now()));

        // 1b. Transport::Player(Volume) hits natural EOF during set_mixer_peer (even with lost reply).
        let mut active = make_active(false);
        let ticket = start_ticket(&mut active, Transport::Player(SettingChange::Volume { from: 40, to: 50 }));
        let mut lines = readback_lines(0, false).to_vec();
        lines.push(eof_event.to_string());
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut ipc = peer(&refs);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        let mut plan = PlaybackPlan::new(2);
        let end = apply_player_setting_peer(
            &mut ipc, &mut serial, &mut events,
            SettingChange::Volume { from: 40, to: 50 },
            &mut plan, PlaybackIntent::Album, 0,
            |mix| PlayerSettings { mix, repeat: RepeatMode::Off, shuffle: false, album: true, can_shuffle: true },
            || Ok(true),
        ).unwrap();
        assert_eq!(end, PlaybackEnd::Eof);
        assert!(String::from_utf8_lossy(&ipc.get_ref().requests).contains("\"volume\",50"));
        assert!(active.retire_ticket(5, &grant, ticket));
        assert!(active.claim_album_end(5, &grant, ClockStamp::now()));

        // 1c. Transport::Player(Repeat) applies in cmd, then immediately following truth_peer hits EOF.
        let mut active = make_active(false);
        let _ticket = start_ticket(&mut active, Transport::Player(SettingChange::Repeat { from: RepeatMode::Off }));
        let mut lines = readback_lines(0, false).to_vec();
        lines.push(eof_event.to_string());
        lines.push("{\"request_id\":10,\"error\":\"property unavailable\"}".to_string());
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut ipc = peer(&refs);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        let mut plan = PlaybackPlan::new(2);
        let end = apply_player_setting_peer(
            &mut ipc, &mut serial, &mut events,
            SettingChange::Repeat { from: RepeatMode::Off },
            &mut plan, PlaybackIntent::Album, 1,
            |mix| PlayerSettings { mix, repeat: RepeatMode::Off, shuffle: false, album: true, can_shuffle: true },
            || Ok(true),
        ).unwrap();
        assert_eq!(end, PlaybackEnd::None);
        assert_eq!(plan.repeat, RepeatMode::All);
        assert!(matches!(truth_peer(&mut ipc, &mut serial, &mut events).unwrap(), PlaybackRead::Eof));
        assert!(active.retire_started_for_eof(5, &grant, 6));
        assert!(active.claim_album_end(5, &grant, ClockStamp::now()));
        assert_eq!(plan.after(PlaybackIntent::Album, 1), Some(0));

        // 2a. Playing Seek hits natural EOF during preflight clock_values_peer.
        let mut active = make_active(false);
        let ticket = start_ticket(&mut active, Transport::Seek(30_000));
        let mut ipc = peer(&[
            eof_event,
            "{\"request_id\":1,\"error\":\"property unavailable\"}",
            "{\"request_id\":2,\"error\":\"property unavailable\"}",
            "{\"request_id\":3,\"error\":\"property unavailable\"}",
        ]);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(false), ClockStamp::now());
        let outcome = seek_peer(&mut ipc, &mut serial, &mut events, 30_000, false, |_| true).unwrap();
        assert_eq!(outcome, SeekOutcome::Eof);
        assert!(!String::from_utf8_lossy(&ipc.get_ref().requests).contains("\"seek\""));
        assert!(active.retire_ticket(5, &grant, ticket));
        assert!(active.claim_album_end(5, &grant, ClockStamp::now()));

        // 2b. Playing end-of-track Seek (duration - 1ms) crossing last frame preserves playing_at
        // and classifies end-file(reason:eof) as legitimate EOF instead of Err(denied()).
        let mut active = make_active(false);
        let ticket = start_ticket(&mut active, Transport::Seek(59_999));
        let mut ipc = peer(&[
            "{\"request_id\":1,\"error\":\"success\",\"data\":59.5}",
            "{\"request_id\":2,\"error\":\"success\",\"data\":60.0}",
            "{\"request_id\":3,\"error\":\"success\",\"data\":true}",
            eof_event,
            "{\"request_id\":4,\"error\":\"success\"}",
        ]);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(false), ClockStamp::now());
        let outcome = seek_peer(&mut ipc, &mut serial, &mut events, 59_999, false, |_| true).unwrap();
        assert_eq!(outcome, SeekOutcome::Eof);
        assert!(String::from_utf8_lossy(&ipc.get_ref().requests).contains("\"seek\",59.999"));
        assert!(events.playing_at.is_some());
        assert!(active.retire_ticket(5, &grant, ticket));
        assert!(active.claim_album_end(5, &grant, ClockStamp::now()));

        // 2c. Playing end-of-track Seek succeeds, then EOF arrives on immediately following truth_peer.
        let mut active = make_active(false);
        let ticket = start_ticket(&mut active, Transport::Seek(59_999));
        let mut ipc = peer(&[
            "{\"request_id\":1,\"error\":\"success\",\"data\":59.5}",
            "{\"request_id\":2,\"error\":\"success\",\"data\":60.0}",
            "{\"request_id\":3,\"error\":\"success\",\"data\":true}",
            "{\"request_id\":4,\"error\":\"success\"}",
            eof_event,
            "{\"request_id\":5,\"error\":\"property unavailable\"}",
        ]);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(false), ClockStamp::now());
        let outcome = seek_peer(&mut ipc, &mut serial, &mut events, 59_999, false, |_| true).unwrap();
        assert_eq!(outcome, SeekOutcome::Accepted(59_500));
        active.note_seek_accepted(5, &grant, ticket, 59_500);
        assert!(matches!(truth_peer(&mut ipc, &mut serial, &mut events).unwrap(), PlaybackRead::Eof));
        assert!(active.retire_started_for_eof(5, &grant, 6));
        assert!(active.claim_album_end(5, &grant, ClockStamp::now()));

        // 3a. Paused end-of-track Seek (duration - 1ms) crossing last frame during seek RPC:
        // must NOT fail with Err(denied()) and must NOT classify as auto-advance PlaybackEnd::Eof.
        let mut active = make_active(true);
        let ticket = start_ticket(&mut active, Transport::Seek(59_999));
        let mut ipc = peer(&[
            "{\"request_id\":1,\"error\":\"success\",\"data\":59.5}",
            "{\"request_id\":2,\"error\":\"success\",\"data\":60.0}",
            "{\"request_id\":3,\"error\":\"success\",\"data\":true}",
            eof_event,
            "{\"request_id\":4,\"error\":\"success\"}",
        ]);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(true), ClockStamp::now());
        let outcome = seek_peer(&mut ipc, &mut serial, &mut events, 59_999, true, |_| true).unwrap();
        assert_eq!(outcome, SeekOutcome::PausedEof);
        assert!(events.playing_at.is_none());
        assert!(events.end().is_err(), "paused end-seek must never classify as auto-advance EOF");
        assert!(active.claim_paused_seek_reload(5, &grant, 6, Some(ticket), ClockStamp::now()));
        assert!(active.pending.is_none());

        // 3b. Paused end-of-track Seek succeeds, then end-file arrives on immediately following truth_peer.
        let mut active = make_active(true);
        let ticket = start_ticket(&mut active, Transport::Seek(59_999));
        let mut ipc = peer(&[
            "{\"request_id\":1,\"error\":\"success\",\"data\":59.5}",
            "{\"request_id\":2,\"error\":\"success\",\"data\":60.0}",
            "{\"request_id\":3,\"error\":\"success\",\"data\":true}",
            "{\"request_id\":4,\"error\":\"success\"}",
            eof_event,
            "{\"request_id\":5,\"error\":\"property unavailable\"}",
        ]);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(true), ClockStamp::now());
        let outcome = seek_peer(&mut ipc, &mut serial, &mut events, 59_999, true, |_| true).unwrap();
        assert_eq!(outcome, SeekOutcome::Accepted(59_500));
        active.note_seek_accepted(5, &grant, ticket, 59_500);
        assert!(matches!(truth_peer(&mut ipc, &mut serial, &mut events).unwrap(), PlaybackRead::PausedSeekEof));
        assert!(active.claim_paused_seek_reload(5, &grant, 6, None, ClockStamp::now()));
        assert!(active.pending.is_none());

        // 3c. Normal paused seek followed by paused readback disarms paused_seek_at so later
        // unsolicited end-file while paused still fails closed.
        let mut lines = vec![
            "{\"request_id\":1,\"error\":\"success\",\"data\":59.5}".to_string(),
            "{\"request_id\":2,\"error\":\"success\",\"data\":60.0}".to_string(),
            "{\"request_id\":3,\"error\":\"success\",\"data\":true}".to_string(),
            "{\"request_id\":4,\"error\":\"success\"}".to_string(),
        ];
        lines.extend(readback_lines(4, true));
        lines.push(eof_event.to_string());
        lines.push("{\"request_id\":14,\"error\":\"property unavailable\"}".to_string());
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut ipc = peer(&refs);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(true), ClockStamp::now());
        assert_eq!(seek_peer(&mut ipc, &mut serial, &mut events, 30_000, true, |_| true).unwrap(), SeekOutcome::Accepted(59_500));
        assert!(matches!(truth_peer(&mut ipc, &mut serial, &mut events).unwrap(), PlaybackRead::State(Some((true, _, _)))));
        assert!(events.paused_seek_at.is_none());
        assert!(truth_peer(&mut ipc, &mut serial, &mut events).is_err());

        // 3d. Refused paused seek disarms paused_seek_at, and error end-file during paused seek fails closed.
        let mut ipc = peer(&[
            "{\"request_id\":1,\"error\":\"success\",\"data\":59.5}",
            "{\"request_id\":2,\"error\":\"success\",\"data\":60.0}",
            "{\"request_id\":3,\"error\":\"success\",\"data\":true}",
            "{\"request_id\":4,\"error\":\"property error\"}",
        ]);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(true), ClockStamp::now());
        assert_eq!(seek_peer(&mut ipc, &mut serial, &mut events, 59_999, true, |_| true).unwrap(), SeekOutcome::NotAccepted);
        assert!(events.paused_seek_at.is_none());

        let mut ipc = peer(&[
            "{\"request_id\":1,\"error\":\"success\",\"data\":59.5}",
            "{\"request_id\":2,\"error\":\"success\",\"data\":60.0}",
            "{\"request_id\":3,\"error\":\"success\",\"data\":true}",
            "{\"event\":\"end-file\",\"playlist_entry_id\":7,\"reason\":\"error\"}",
            "{\"request_id\":4,\"error\":\"success\"}",
        ]);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(true), ClockStamp::now());
        assert!(seek_peer(&mut ipc, &mut serial, &mut events, 59_999, true, |_| true).is_err());
    }

    #[test]
    fn m31x_output_loss_pauses_suspends_past_4s_and_recovers_or_stops() {
        struct FakePeer {
            replies: io::Cursor<Vec<u8>>,
            requests: Vec<u8>,
        }
        impl Read for FakePeer {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.replies.read(buf)
            }
        }
        impl Write for FakePeer {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.requests.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let peer = |lines: &[String]| {
            let mut body = lines.join("\n");
            if !body.is_empty() {
                body.push('\n');
            }
            BufReader::new(FakePeer {
                replies: io::Cursor::new(body.into_bytes()),
                requests: Vec::new(),
            })
        };
        let confirmed_lines = |base: u64, paused: bool| {
            vec![
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":\"fd://0\"}}", base + 1),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":\"pipewire\"}}", base + 2),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":{{\"format\":\"s16\",\"samplerate\":48000,\"channel-count\":2}}}}", base + 3),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":{paused}}}", base + 4),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":12.5}}", base + 5),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":60.0}}", base + 6),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":true}}", base + 7),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":40.0}}", base + 8),
                format!("{{\"request_id\":{},\"error\":\"success\",\"data\":false}}", base + 9),
            ]
        };

        let start = Instant::now();
        let at = |mono_ms, boot_ms| ClockStamp {
            mono: start + Duration::from_millis(mono_ms),
            boot: Some(Duration::from_millis(boot_ms)),
        };

        // Cold start without ever confirming output still fails closed after 4s (including CLOCK_BOOTTIME jump).
        let mut cold = OutputMonitor::new(at(0, 1_000));
        assert!(cold.observe_state(false, true, at(4_000, 5_000), || panic!("cold start should not pause")).is_ok());
        assert!(cold.observe_state(false, true, at(4_001, 5_001), || panic!("cold start should not pause")).is_err());
        let mut cold_suspend = OutputMonitor::new(at(0, 1_000));
        assert!(cold_suspend.observe_state(false, true, at(50, 5_001), || panic!("boottime jump fails cold start")).is_err());

        // Confirmed playback -> PipeWire output loss (current-ao: null, then audio-out-params: null)
        // pauses mpv once, stays suspended past 4s preserving plan/queue, allows Stop, and recovers.
        let mut lines = confirmed_lines(0, false); // req 1..=9
        // First loss: current-ao returns null (req 10, 11), then pause_peer sends set_property pause true (req 12).
        lines.push("{\"request_id\":10,\"error\":\"success\",\"data\":\"fd://0\"}".into());
        lines.push("{\"request_id\":11,\"error\":\"success\",\"data\":null}".into());
        lines.push("{\"request_id\":12,\"error\":\"success\"}".into());
        // Second loss > 4s later: audio-out-params returns null (req 13, 14, 15); already paused, no duplicate pause.
        lines.push("{\"request_id\":13,\"error\":\"success\",\"data\":\"fd://0\"}".into());
        lines.push("{\"request_id\":14,\"error\":\"success\",\"data\":\"pipewire\"}".into());
        lines.push("{\"request_id\":15,\"error\":\"success\",\"data\":null}".into());
        // Recovery at +10s: confirmed paused readback (req 16..=24).
        lines.extend(confirmed_lines(15, true));

        let mut ipc = peer(&lines);
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        let mut monitor = OutputMonitor::new(at(0, 1_000));
        let mut plan = PlaybackPlan::new(3);
        plan.repeat = RepeatMode::All;
        plan.set_shuffle(1, true, |idx| (3 - idx) as u64);

        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let path = Path::new("disc-1/02.flac");
        let mut active = Active::new(grant.clone(), 5);
        active.grant_seen_at = at(0, 1_000);

        // 1. Confirmed readback.
        let PlaybackRead::State(Some((paused, vals, _mix))) = truth_peer(&mut ipc, &mut serial, &mut events).unwrap() else {
            panic!("expected confirmed readback");
        };
        assert!(!paused);
        assert!(monitor.observe_state(true, false, at(10, 1_010), || panic!("no pause")).is_ok());
        assert!(monitor.confirmed && !monitor.paused_for_loss);
        let snap = Snapshot { app_id: 4, title: "Track 2".into(), paused, can_next: true, can_previous: true, generation: 6 };
        assert!(active.worker_clock_readback(5, &grant, 6, Some(snap), path, Some(vals), at(10, 1_010)));

        // 2. Output loss with pending command still marks output_unknown and pauses mpv once.
        active.pending = Some(PendingTransport {
            generation: 6, action: Transport::Seek(30_000), queued_at: at(20, 1_020), started_at: Some(at(20, 1_020)),
        });
        assert!(matches!(truth_peer(&mut ipc, &mut serial, &mut events).unwrap(), PlaybackRead::OutputAbsent));
        assert!(monitor.observe_state(false, true, at(100, 1_100), || {
            pause_peer(&mut ipc, &mut serial, &mut events, true)
        }).is_ok());
        assert!(monitor.paused_for_loss);
        assert!(events.playing_at.is_none());
        assert!(active.worker_clock_readback(5, &grant, 6, None, path, None, at(100, 1_100)));
        assert!(active.note_output_unknown(5, &grant, 6, at(100, 1_100)));
        assert!(active.output_unconfirmed_at(at(150, 1_150)));
        assert!(active.admits_transport(6, Transport::Stop, at(150, 1_150)));

        // 3. Past 4s (+6s) with audio-out-params null: stays alive, does not re-send pause, preserves plan.
        assert!(matches!(truth_peer(&mut ipc, &mut serial, &mut events).unwrap(), PlaybackRead::OutputAbsent));
        assert!(monitor.observe_state(false, true, at(6_100, 7_100), || {
            panic!("already paused for output loss")
        }).is_ok());
        assert_eq!(plan.repeat, RepeatMode::All);
        assert!(plan.shuffle);

        // 4. Recovery at +10s: confirmed paused readback clears paused_for_loss and restores active view.
        let PlaybackRead::State(Some((paused, vals, _mix))) = truth_peer(&mut ipc, &mut serial, &mut events).unwrap() else {
            panic!("expected recovered readback");
        };
        assert!(paused);
        assert!(monitor.observe_state(true, false, at(10_100, 11_100), || panic!("no pause")).is_ok());
        assert!(!monitor.paused_for_loss);
        active.retire_pending();
        let recovered = Snapshot { app_id: 4, title: "Track 2".into(), paused: true, can_next: true, can_previous: true, generation: 6 };
        assert!(active.worker_clock_readback(5, &grant, 6, Some(recovered), path, Some(vals), at(10_100, 11_100)));
        assert!(!active.output_unconfirmed_at(at(10_110, 11_110)));
        assert_eq!(active.published_view_at(at(10_110, 11_110)).map(|v| v.paused), Some(true));

        let sent = String::from_utf8_lossy(&ipc.get_ref().requests);
        assert_eq!(sent.matches("\"set_property\",\"pause\",true").count(), 1);
    }


    #[test]
    fn m43l_qam_scrub_fake_ipc_preserves_only_the_presented_timescale() {
        struct FakePeer { replies: io::Cursor<Vec<u8>>, requests: Vec<u8> }
        impl Read for FakePeer {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> { self.replies.read(buf) }
        }
        impl Write for FakePeer {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.requests.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let grant = Grant { owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None) };
        for (shown_duration, live_duration, expected_ms) in [
            (120_000, 240_000, None),
            (120_000, 120_000, Some(89_999)),
            (240_000, 240_000, Some(179_999)),
        ] {
            let mut active = Active::new(grant.clone(), 5);
            let seen = active.grant_seen_at;
            let stamp = |ms| seen.plus(Duration::from_millis(ms));
            let publish = |active: &mut Active, position, duration, at| {
                let view = Snapshot { app_id: 4, title: "Fixture".into(), paused: false,
                    can_next: false, can_previous: false, generation: 6 };
                assert!(active.worker_clock_readback(5, &grant, 6, Some(view),
                    Path::new("synthetic-track"),
                    Some(ClockValues::new(Some(position), Some(duration), true)), at));
            };
            publish(&mut active, 20_000, shown_duration, stamp(1));
            let action = active.clock_view(stamp(1)).unwrap().qam_scrub(5, 0.75).unwrap();
            let mut enqueued = None;
            assert!(enqueue_transport(&mut active, 6, action, stamp(2), |token, ticket| {
                assert_eq!(token, 5);
                enqueued = Some(ticket);
                true
            }));
            let queued = enqueued.unwrap();
            let ticket = active.consume_pending(queued, stamp(3)).unwrap();
            assert!(active.consume_pending(queued, stamp(3)).is_none());

            // Make both clocks agree again *after* consumption; a plain
            // in-bounds seek would now be allowed in the old timeline race.
            publish(&mut active, 21_000, live_duration, stamp(4));
            let replies = [
                json!({"request_id": 1, "error": "success", "data": 22.5}),
                json!({"request_id": 2, "error": "success", "data": live_duration / 1000}),
                json!({"request_id": 3, "error": "success", "data": true}),
                json!({"request_id": 4, "error": "success"}),
            ].map(|v| v.to_string() + "\n").concat();
            let mut peer = BufReader::new(FakePeer {
                replies: io::Cursor::new(replies.into_bytes()),
                requests: Vec::new(),
            });
            let mut serial = 0;
            let mut events = PlaybackEvents::default();
            let target = action.seek_ms().unwrap();
            let result = seek_peer(&mut peer, &mut serial, &mut events, target, false, |values| {
                assert!(values.admits(target), "in-bounds in both timelines");
                active.seek_preflight_current(5, &grant, ticket, values, stamp(5))
            }).unwrap();
            let commands: Vec<Value> = std::str::from_utf8(&peer.get_ref().requests).unwrap().lines()
                .map(|line| serde_json::from_str(line).unwrap()).collect();
            let seeks: Vec<_> = commands.iter().filter(|v| v["command"][0] == "seek").collect();
            if let Some(ms) = expected_ms {
                assert_eq!(result, SeekOutcome::Accepted(22_500));
                assert_eq!(seeks.len(), 1);
                assert_eq!(seeks[0]["command"], json!(["seek", ms as f64 / 1000.0, "absolute+exact"]));
            } else {
                assert_eq!(result, SeekOutcome::NotAccepted);
                assert!(seeks.is_empty(), "a stale seek reached fake IPC");
            }
        }
    }

    #[test]
    fn m45s_qam_step_fake_ipc_rejects_retired_presentation() {
        use std::io::Cursor;

        struct FakePeer {
            replies: Cursor<Vec<u8>>,
            requests: Vec<u8>,
        }
        impl Read for FakePeer {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.replies.read(buf)
            }
        }
        impl Write for FakePeer {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.requests.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let grant = Grant { owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None) };
        for (delta, target) in [(-1, 10_000), (1, 30_000)] {
            for case in ["same", "corrected", "replaced", "expired", "cancelled"] {
                let mut active = Active::new(grant.clone(), 5);
                let seen = active.grant_seen_at;
                let stamp = |ms| seen.plus(Duration::from_millis(ms));
                let publish = |active: &mut Active, generation, duration, at| {
                    let view = Snapshot { app_id: 4, title: "Fixture".into(), paused: false,
                        can_next: false, can_previous: false, generation };
                    assert!(active.worker_clock_readback(5, &grant, generation, Some(view),
                        Path::new("synthetic-track"),
                        Some(ClockValues::new(Some(20_000), Some(duration), true)), at));
                };

                publish(&mut active, 6, 120_000, stamp(1));
                let clock = active.clock_view(stamp(1)).unwrap();
                assert!(clock.qam_seek_step(5, 0).is_none());
                let action = clock.qam_seek_step(5, delta).unwrap();
                assert_eq!(action.seek_ms(), Some(target));
                let mut queued = None;
                assert!(enqueue_transport(&mut active, 6, action, stamp(2), |token, ticket| {
                    assert_eq!(token, 5);
                    queued.replace(ticket).is_none()
                }));
                let queued = queued.unwrap();
                let ticket = active.consume_pending(queued, stamp(3)).unwrap();
                assert!(active.consume_pending(queued, stamp(3)).is_none());

                let duration = if case == "corrected" { 240_000 } else { 120_000 };
                let generation = if case == "replaced" { 7 } else { 6 };
                publish(&mut active, generation, duration, stamp(4));
                if case == "cancelled" {
                    assert!(active.close_readback(6));
                }
                let now = if case == "expired" { ticket.queued_at.plus(FRESH).plus(Duration::from_millis(1)) }
                    else { stamp(5) };
                if case == "expired" {
                    // Keep the new readback fresh, but never refresh the old press.
                    publish(&mut active, generation, duration, now);
                }
                let replies = [
                    json!({"request_id": 1, "error": "success", "data": 22.5}),
                    json!({"request_id": 2, "error": "success", "data": duration / 1000}),
                    json!({"request_id": 3, "error": "success", "data": true}),
                    json!({"request_id": 4, "error": "success"}),
                ].map(|v| v.to_string() + "\n").concat();
                let mut peer = BufReader::new(FakePeer {
                    replies: Cursor::new(replies.into_bytes()),
                    requests: Vec::new(),
                });
                let result = seek_peer(&mut peer, &mut 0, &mut PlaybackEvents::default(), target,
                    false, |values| {
                        assert!(values.admits(target), "{case}: old target must remain in bounds");
                        active.seek_preflight_current(5, &grant, ticket, values, now)
                    }).unwrap();
                let seeks: Vec<Value> = std::str::from_utf8(&peer.get_ref().requests).unwrap().lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .filter(|v| v["command"][0] == "seek").collect();
                if case == "same" {
                    assert_eq!(result, SeekOutcome::Accepted(22_500));
                    assert_eq!(seeks.len(), 1);
                    assert_eq!(seeks[0]["command"], json!(["seek", target as f64 / 1000.0, "absolute+exact"]));
                } else {
                    assert_eq!(result, SeekOutcome::NotAccepted, "{case}");
                    assert!(seeks.is_empty(), "{case}: stale Step reached fake IPC");
                }
            }
        }
    }

    #[test]
    fn m43d_natural_eof_recovers_only_exact_preflight_refusal() {
        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let clock = Instant::now();
        let at = |ms| ClockStamp {
            mono: clock + Duration::from_millis(ms),
            boot: Some(Duration::from_millis(1000 + ms)),
        };
        let publish = |active: &mut Active, generation, seen| {
            let snapshot = Snapshot {
                app_id: 4, title: "silent fixture".into(), paused: false,
                can_next: true, can_previous: true, generation,
            };
            assert!(active.worker_readback(5, &grant, Some(snapshot), seen));
        };
        let make = |action| {
            let mut active = Active::new(grant.clone(), 5);
            active.grant_seen_at = at(0);
            publish(&mut active, 6, at(0));
            let queued = PendingTransport {
                generation: 6, action, queued_at: at(10), started_at: None,
            };
            active.pending = Some(queued);
            (active, queued)
        };

        for (action, repeat, expected) in [
            (Transport::Previous, RepeatMode::All, Some(0)),
            (Transport::Previous, RepeatMode::One, Some(2)),
            (Transport::Next, RepeatMode::All, Some(0)),
            (Transport::Previous, RepeatMode::Off, None),
        ] {
            let (mut active, queued) = make(action);
            let mut plan = PlaybackPlan::new(3);
            plan.repeat = repeat;
            assert_eq!(arbitrate_natural_eof(&mut active, 5, &grant, 6, at(20)),
                (true, None), "an admitted manual press still gets first refusal");
            let ticket = active.consume_pending(queued, at(30)).unwrap();
            assert!(active.reject_skip_preflight(5, &grant, ticket, at(40)));
            assert!(active.worker_readback(5, &grant, None, at(45)));
            assert_eq!(active.pending, Some(ticket), "absent playback alone is not EOF");
            assert_eq!(arbitrate_natural_eof(&mut active, 5, &grant, 6, at(50)), (false, None));
            assert_eq!(active.pending, None, "terminal readback retires the refused press");
            assert_eq!(plan.after(PlaybackIntent::Album, 2), expected);
            if expected.is_some() {
                assert!(active.claim_album_end(5, &grant, at(51)));
            }
            publish(&mut active, 7, at(60));
            assert!(active.consume_pending(queued, at(61)).is_none());
            assert_eq!(arbitrate_natural_eof(&mut active, 5, &grant, 6, at(62)), (false, None));
            assert!(active.published_view_at(at(63)).is_some_and(|v| v.generation == 7));
        }

        let (mut active, queued) = make(Transport::Previous);
        let ticket = active.consume_pending(queued, at(30)).unwrap();
        assert!(active.reject_skip_preflight(5, &grant, ticket, at(40)));
        let mut other_grant = grant.clone();
        other_grant.app_id += 1;
        assert_eq!(arbitrate_natural_eof(&mut active, 8, &grant, 6, at(50)), (false, None));
        assert_eq!(arbitrate_natural_eof(&mut active, 5, &other_grant, 6, at(50)), (false, None));
        assert_eq!(arbitrate_natural_eof(&mut active, 5, &grant, 7, at(50)), (false, None));
        assert_eq!(active.pending, Some(ticket));

        let (mut handed_off, queued) = make(Transport::Next);
        let started = handed_off.consume_pending(queued, at(30)).unwrap();
        assert!(handed_off.close_readback(6));
        assert_eq!(arbitrate_natural_eof(&mut handed_off, 5, &grant, 6, at(50)), (false, None));
        assert_eq!(handed_off.pending, Some(started), "handoff can never replay the old player");
    }

    #[test]
    fn m31x_eof_applies_unstarted_repeat_and_shuffle_before_advance() {
        struct FakePeer {
            replies: io::Cursor<Vec<u8>>,
        }
        impl Read for FakePeer {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.replies.read(buf)
            }
        }
        impl Write for FakePeer {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let eof_peer = || {
            let body = "{\"event\":\"end-file\",\"playlist_entry_id\":7,\"reason\":\"eof\"}\n{\"request_id\":1,\"error\":\"property unavailable\"}\n";
            BufReader::new(FakePeer { replies: io::Cursor::new(body.as_bytes().to_vec()) })
        };

        let grant = Grant {
            owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None),
        };
        let path = Path::new("disc-2/03.flac");
        let make_active = |repeat: RepeatMode, shuffle: bool| {
            let mut active = Active::new(grant.clone(), 5);
            let now = active.grant_seen_at;
            let view = Snapshot {
                app_id: 4, title: "Track 3".into(), paused: false,
                can_next: false, can_previous: true, generation: 6,
            };
            let vals = ClockValues::new(Some(59_900), Some(60_000), true);
            assert!(active.worker_clock_readback(5, &grant, 6, Some(view), path, Some(vals), now));
            let settings = PlayerSettings {
                mix: PlayerMix { volume: Some(50), muted: Some(false) },
                repeat,
                shuffle,
                album: true,
                can_shuffle: true,
            };
            assert!(active.worker_settings_readback(5, &grant, 6, settings, now));
            active
        };

        // 1. Last track (idx=2 of 3) reaches EOF with unstarted Repeat Off -> All pending.
        let mut active = make_active(RepeatMode::Off, false);
        let now = active.grant_seen_at;
        active.pending = Some(PendingTransport {
            generation: 6,
            action: Transport::Player(SettingChange::Repeat { from: RepeatMode::Off }),
            queued_at: now,
            started_at: None,
        });
        let mut ipc = eof_peer();
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(false), now);
        assert!(matches!(truth_peer(&mut ipc, &mut serial, &mut events).unwrap(), PlaybackRead::Eof));

        let mut plan = PlaybackPlan::new(3);
        let change = active.take_unstarted_plan_change_for_eof(5, &grant, 6, now).unwrap();
        assert!(!active.defer_album_end_for_skip(5, &grant, 6, now));
        assert!(apply_plan_setting(&mut plan, PlaybackIntent::Album, 2, change));
        assert_eq!(plan.repeat, RepeatMode::All);
        assert_eq!(plan.after(PlaybackIntent::Album, 2), Some(0));
        assert!(active.claim_album_end(5, &grant, now));

        // 2. Track 0 of 3 reaches EOF with unstarted Shuffle false -> true pending.
        let mut active = make_active(RepeatMode::Off, false);
        let now = active.grant_seen_at;
        active.pending = Some(PendingTransport {
            generation: 6,
            action: Transport::Player(SettingChange::Shuffle { from: false }),
            queued_at: now,
            started_at: None,
        });
        let mut ipc = eof_peer();
        let mut serial = 0;
        let mut events = PlaybackEvents::default();
        events.bind_entry(Some(7));
        events.note_readback(Some(false), now);
        assert!(matches!(truth_peer(&mut ipc, &mut serial, &mut events).unwrap(), PlaybackRead::Eof));

        let mut plan = PlaybackPlan::new(3);
        let change = active.take_unstarted_plan_change_for_eof(5, &grant, 6, now).unwrap();
        assert!(!active.defer_album_end_for_skip(5, &grant, 6, now));
        assert!(apply_plan_setting(&mut plan, PlaybackIntent::Album, 0, change));
        assert!(plan.shuffle);
        assert_eq!(plan.order[0], 0);
        assert_eq!(plan.after(PlaybackIntent::Album, 0), Some(plan.order[1]));
        assert!(active.claim_album_end(5, &grant, now));
    }

    #[test]
    fn m49l_next_previous_same_title_keeps_exact_generation_and_metadata() {
        // No file is opened: the handle is a synthetic metadata sentinel.
        // These entries deliberately have the same displayed title and length.
        let tracks = [
            Track { rel: "Disc 1/01.flac".into(), title: "Fixture".into(),
                format: "flac", stamp: Stamp(1, 11, 42, 7, 8) },
            Track { rel: "Disc 2/01.flac".into(), title: "Fixture".into(),
                format: "flac", stamp: Stamp(1, 21, 42, 7, 8) },
        ];
        let grant = Grant { owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None) };
        let token = 5;
        let mut active = Active::new(grant.clone(), token);
        let origin = active.grant_seen_at;
        let at = |ms| origin.plus(Duration::from_millis(ms));
        let plan = PlaybackPlan::new(tracks.len());
        let snapshot = |idx: usize, generation: u64| {
            let (can_next, can_previous) = plan.skip_availability(PlaybackIntent::Album, idx).unwrap();
            Snapshot { app_id: grant.app_id, title: tracks[idx].title.clone(),
                paused: false, can_next, can_previous, generation }
        };
        let values = |idx: usize| ClockValues::new(Some(1_000), Some(if idx == 0 { 10_000 } else { 20_000 }), true);
        let settings = |idx: usize| PlayerSettings { mix: PlayerMix { volume: Some(if idx == 0 { 20 } else { 40 }),
            muted: Some(idx == 1) }, album: true, can_shuffle: true, ..Default::default() };
        let publish = |active: &mut Active, idx: usize, generation: u64, seen: ClockStamp| {
            assert!(active.worker_clock_readback(token, &grant, generation, Some(snapshot(idx, generation)),
                &tracks[idx].rel, Some(values(idx)), seen));
            assert!(active.worker_settings_readback(token, &grant, generation, settings(idx), seen));
        };
        publish(&mut active, 0, 6, at(1));

        for (idx, target, generation, successor, action, base_ms) in [
            (0, 1, 6, 7, Transport::Next, 10),
            (1, 0, 7, 8, Transport::Previous, 20),
        ] {
            assert!(active.published_view_at(at(base_ms)).is_some_and(|v| v.generation == generation));
            let mut queued = None;
            assert!(enqueue_transport(&mut active, generation, action, at(base_ms), |t, ticket| {
                assert_eq!(t, token);
                queued = Some(ticket);
                true
            }));
            let queued = queued.unwrap();
            let ticket = active.consume_pending(queued, at(base_ms + 1)).unwrap();
            assert!(active.published_view_at(at(base_ms + 1)).is_none());

            let prepared = prepare_skip(&plan, PlaybackIntent::Album, idx, action,
                || active.skip_preflight_current(token, &grant, ticket, at(base_ms + 2)),
                |requested| {
                    assert_eq!(requested, target);
                    let track = &tracks[requested];
                    validate_entry(track, |rel| {
                        assert_eq!(rel, tracks[target].rel.as_path());
                        Ok((track.stamp, true, track.stamp))
                    })
                }).unwrap();
            let next = prepared.handoff(generation, |retired| {
                assert_eq!(retired, generation);
                Ok(())
            }, |prepared_idx, handle| {
                assert_eq!(prepared_idx, target);
                assert_eq!(handle, tracks[target].stamp);
                assert!(active.skip_preflight_current(token, &grant, ticket, at(base_ms + 3)));
                assert!(active.close_readback(generation));
                Ok(successor)
            }).unwrap();

            // Even a fresh timestamp from the closed predecessor cannot make
            // an old clock/toggle or output status visible during the handoff.
            let late = at(base_ms + 4);
            assert!(!active.worker_clock_readback(token, &grant, generation, Some(snapshot(idx, generation)),
                &tracks[idx].rel, Some(values(idx)), late));
            assert!(!active.worker_settings_readback(token, &grant, generation, settings(idx), late));
            assert!(!active.note_output_unknown(token, &grant, generation, late));
            assert!(active.clock_view(late).is_none());
            publish(&mut active, target, next, at(base_ms + 5));
            assert!(active.pending.is_none());
            assert!(active.consume_pending(queued, at(base_ms + 6)).is_none());

            for old in 6..next {
                // In the return leg the first A's path and display title are
                // identical to the new A. Only the new generation owns them.
                let old_idx = if old == 6 { 0 } else { 1 };
                assert!(!active.worker_clock_readback(token, &grant, old, Some(snapshot(old_idx, old)),
                    &tracks[old_idx].rel, Some(values(old_idx)), at(base_ms + 7)));
                assert!(!active.worker_settings_readback(token, &grant, old, settings(old_idx), at(base_ms + 7)));
            }
            let DetailReadback::Ready(view, clock, Some(mix)) = active.detail_view(grant.app_id, &grant.root,
                |clock| clock.matches_track(&grant.root, &grant.root.join(&tracks[target].rel)), at(base_ms + 8)).unwrap()
                else { panic!("the exact successor must supply positive readback") };
            assert_eq!(view, snapshot(target, successor));
            assert_eq!(clock.duration_ms, values(target).duration_ms);
            assert_eq!(clock.generation, successor);
            assert_eq!(mix, settings(target));
            assert!(active.detail_view(grant.app_id, &grant.root,
                |clock| clock.matches_track(&grant.root, &grant.root.join(&tracks[idx].rel)), at(base_ms + 8)).is_none());
        }
    }

    #[test]
    fn m49l_revoked_access_during_metadata_preflight_cannot_represent_playable() {
        let grant = Grant { owner: 1, epoch: 2, catalog_turn: 3, app_id: 4,
            root: "synthetic".into(), installed: (1, None, None) };
        let track = Track { rel: "Disc 2/01.flac".into(), title: "Fixture".into(),
            format: "flac", stamp: Stamp(1, 21, 42, 7, 8) };
        for changed_entry in [false, true] {
            let token = 5;
            let mut active = Active::new(grant.clone(), token);
            let at = active.grant_seen_at;
            let now = |ms| at.plus(Duration::from_millis(ms));
            let snapshot = Snapshot { app_id: grant.app_id, title: "Fixture".into(), paused: false,
                can_next: true, can_previous: false, generation: 6 };
            let values = ClockValues::new(Some(1_000), Some(10_000), true);
            assert!(active.worker_clock_readback(token, &grant, 6, Some(snapshot.clone()),
                Path::new("Disc 1/01.flac"), Some(values), now(1)));
            let mut queued = None;
            assert!(enqueue_transport(&mut active, 6, Transport::Next, now(2), |_, ticket| {
                queued = Some(ticket);
                true
            }));
            let ticket = active.consume_pending(queued.unwrap(), now(3)).unwrap();
            let shared = Arc::new(Mutex::new(Some(active)));
            let live = || shared.lock().unwrap().as_ref().is_some_and(|a|
                a.skip_preflight_current(token, &grant, ticket, now(4)));
            let opened = std::cell::Cell::new(0);
            let prepared = prepare_skip(&PlaybackPlan::new(2), PlaybackIntent::Album, 0, Transport::Next,
                live, |requested| {
                    assert_eq!(requested, 1);
                    opened.set(opened.get() + 1);
                    validate_entry(&track, |rel| {
                        assert_eq!(rel, track.rel.as_path());
                        // A catalogue revocation while the exact metadata
                        // request is outstanding clears the live grant.
                        retain_grant(&mut shared.lock().unwrap(), |_| None);
                        let stamp = if changed_entry { Stamp(1, 22, 42, 7, 8) } else { track.stamp };
                        Ok((stamp, true, stamp))
                    })
                });
            assert!(prepared.is_none());
            assert_eq!(opened.get(), 1); // no fallback entry was inspected
            assert!(!current(&shared, token));
            assert!(shared.lock().unwrap().is_none());

            // Same app/root, renewed catalog identity and a new token. Late
            // old transport callbacks and old retirement cannot populate it.
            let replacement = Grant { catalog_turn: grant.catalog_turn + 1, ..grant.clone() };
            *shared.lock().unwrap() = Some(Active::new(replacement.clone(), 9));
            retire(&shared, token);
            let mut slot = shared.lock().unwrap();
            let fresh = slot.as_mut().unwrap();
            let seen = fresh.grant_seen_at.plus(Duration::from_millis(1));
            assert!(!fresh.worker_clock_readback(token, &grant, 6, Some(snapshot.clone()),
                &track.rel, Some(values), seen));
            assert!(!fresh.worker_settings_readback(token, &grant, 6, PlayerSettings::default(), seen));
            assert!(fresh.clock_view(seen).is_none());
            assert!(fresh.detail_view(grant.app_id, &grant.root, |_| true, seen).is_none());
            assert!(fresh.worker_clock_readback(9, &replacement, 10, Some(Snapshot {
                generation: 10, ..snapshot.clone()
            }), &track.rel, Some(values), seen));
            assert!(fresh.clock_view(seen).is_some_and(|clock| clock.generation == 10
                && clock.matches_track(&replacement.root, &replacement.root.join(&track.rel))));
        }
    }
}
