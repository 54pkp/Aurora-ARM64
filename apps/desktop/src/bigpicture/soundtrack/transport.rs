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
// One event latch belongs to one private socket and one fixed stdin entry.
// Never infer EOF from a process exit, a property going absent, or a reply ID.
#[derive(Default)]
struct PlaybackEvents {
    entry: Option<u64>,
    saw_start: bool,
    playing_at: Option<ClockStamp>,
    end: Option<bool>,
    end_at:Option<ClockStamp>,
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
                    self.end = Some(false);
                }
                self.saw_start = true;
                self.bind_entry(entry());
            }
            Some("end-file") => {
                self.end_at=Some(now);
                self.end = Some(
                    self.end.is_none()
                        && self.entry.is_some()
                        && self.entry == entry()
                        && msg.get("reason").and_then(Value::as_str) == Some("eof")
                        && msg.get("file_error").is_none_or(Value::is_null)
                        && self.playing_at.is_some_and(|at| {
                            now.fresh_since(at)
                        }),
                );
            }
            Some("shutdown" | "queue-overflow") => self.end = Some(false),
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
            self.end = Some(false);
        } else {
            self.entry = entry;
        }
    }

    fn note_readback(&mut self, paused: Option<bool>, now: impl Into<ClockStamp>) {
        match paused {
            Some(false) => self.playing_at = Some(now.into()),
            Some(true) => self.playing_at = None,
            // An EOF can remove path/output during the successive RPCs;
            // let the prior authenticated, short-lived readback age out.
            None => {}
        }
    }

    fn end_current(&self,now:ClockStamp)->io::Result<bool>{
        if self.end==Some(true)&&!self.end_at.is_some_and(|at|now.fresh_since(at)){return Err(denied());}
        self.end()
    }
    fn end(&self) -> io::Result<bool> {
        match self.end {
            Some(true) => Ok(true),
            Some(false) => Err(denied()),
            None => Ok(false),
        }
    }
}

enum PlaybackRead {
    State(Option<(bool,ClockValues,PlayerMix)>),
    Eof,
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

fn pause_peer<S: Read + Write>(
    ipc: &mut BufReader<S>, serial: &mut u64, events: &mut PlaybackEvents, on: bool,
) -> io::Result<bool> {
    // Neither acceptance nor refusal re-arms EOF. Require unpaused readback.
    events.playing_at = None;
    Ok(rpc_exchange(ipc, serial, events, json!(["set_property", "pause", on]))?.is_some())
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
        let end = Instant::now() + Duration::from_secs(3);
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
            if !live() || Instant::now() >= end || player.child.0.try_wait()?.is_some() {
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

    fn rpc(&mut self, command: Value) -> io::Result<Option<Value>> {
        rpc_exchange(&mut self.ipc, &mut self.serial, &mut self.events, command)
    }
    fn get(&mut self, name: &str) -> io::Result<Value> {
        Ok(self
            .rpc(json!(["get_property", name]))?
            .unwrap_or(Value::Null))
    }
    fn pause(&mut self, on: bool) -> io::Result<bool> {
        pause_peer(&mut self.ipc, &mut self.serial, &mut self.events, on)
    }
    fn truth(&mut self) -> io::Result<PlaybackRead> {
        if self.child.0.try_wait()?.is_some() {
            return Err(denied());
        }
        if self.events.end_current(ClockStamp::now())? {
            return Ok(PlaybackRead::Eof);
        }
        let read = self.readback();
        // The final metadata RPC may lose its reply after a positively
        // authenticated EOF. Classify that exact current event first.
        if self.events.end_current(ClockStamp::now())? {
            return Ok(PlaybackRead::Eof);
        }
        let read=read?;
        if self.child.0.try_wait()?.is_some() {
            return Err(denied());
        }
        self.events.note_readback(read.map(|(paused,_,_)|paused), ClockStamp::now());
        Ok(PlaybackRead::State(read))
    }

    fn set_mixer(&mut self, property: &'static str, value: Value) -> io::Result<bool> {
        // Only per-player software properties, never ao-volume, ao-mute or a device endpoint.
        if !matches!(property, "volume" | "mute") { return Err(denied()); }
        Ok(self.rpc(json!(["set_property", property, value]))?.is_some())
    }
    fn mixer(&mut self) -> io::Result<PlayerMix> {
        let volume = self.get("volume")?.as_f64().filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
            .map(|v| v.round() as u8);
        Ok(PlayerMix { volume, muted: self.get("mute")?.as_bool() })
    }
    fn readback(&mut self) -> io::Result<Option<(bool,ClockValues,PlayerMix)>> {
        let began = ClockStamp::now();
        let path = self.get("path")?;
        if path.as_str() != Some("fd://0") {
            // A disappearing path can be part of normal teardown. Another
            // path is never evidence for this player's pinned entry.
            if !path.is_null() {
                self.events.playing_at = None;
                if self.events.end.is_some() {
                    return Err(denied());
                }
            }
            return Ok(None);
        }
        let ao = self.get("current-ao")?;
        if ao.as_str() != Some("pipewire") {
            if !ao.is_null() {
                self.events.playing_at = None;
                if self.events.end.is_some() {
                    return Err(denied());
                }
            }
            return Ok(None);
        }
        if !audio_output(&self.get("audio-out-params")?) {
            return Ok(None);
        }
        let Some(paused)=self.get("pause")?.as_bool() else{return Ok(None);};
        let values=self.clock_values()?;
        let mix = self.mixer()?;
        Ok(ClockStamp::now().fresh_since(began).then_some((paused,values,mix)))
    }
    fn clock_values(&mut self)->io::Result<ClockValues>{
        let position=milliseconds(&self.get("time-pos")?);
        let duration=milliseconds(&self.get("duration")?);
        let seekable=self.get("seekable")?.as_bool()==Some(true);
        Ok(ClockValues::new(position,duration,seekable))
    }
    fn seek(&mut self, target: u64, live: impl FnOnce(ClockValues) -> bool) -> io::Result<Option<u64>> {
        // The property RPCs may take long enough to retire the current press.
        // Recheck the exact actor ticket only after those reads, before seeking.
        if self.events.end_current(ClockStamp::now())? { return Ok(None); }
        let clock = self.clock_values()?;
        let Some(origin) = clock.position_ms else { return Ok(None); };
        if !clock.admits(target) || self.events.end_current(ClockStamp::now())? || !live(clock) {
            return Ok(None);
        }
        self.events.playing_at = None;
        // This reply authenticates the request, never its resulting position.
        Ok(self.rpc(json!(["seek",target as f64/1000.0,"absolute+exact"]))?.map(|_| origin))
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
    since: Instant,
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
        Self::select(s, token, g.clone(), album, idx, intent, false, plan, PlayerMix::default())
    }
    fn select(
        s: &Shared,
        token: u64,
        grant: Grant,
        album: Album,
        idx: usize,
        intent: PlaybackIntent,
        after_eof: bool,
        plan: PlaybackPlan,
        mix: PlayerMix,
    ) -> io::Result<Self> {
        let live = || {
            if after_eof {
                s.lock().is_ok_and(|slot| {
                    slot.as_ref().is_some_and(|a| a.album_end_is_current(token, &grant, Instant::now()))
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
        let player = Player::start(f, track.format, s, token, mix, false, live, before_spawn)?;
        Ok(Self {
            token,
            grant,
            intent,
            album,
            idx,
            generation,
            player, plan, mix,
            since: Instant::now(),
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
                    && a.claim_album_end(self.token, &self.grant, Instant::now())
            }) {
                return Ok(None);
            }
        }
        self.player.retire_for_handoff()?;
        // The outgoing entry and the immediate successor must still belong
        // to this pinned list. select revalidates the next file; no skip/rescan.
        self.album.verify_source(&self.grant.root, &self.album.tracks[self.idx])?;
        Self::select(s, self.token, self.grant, self.album, idx, self.intent, true, self.plan, self.mix).map(Some)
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
        let read = match truth {
            PlaybackRead::State(read) => read,
            PlaybackRead::Eof => {
                let defer = s.lock().map_err(|_| denied())?.as_mut().is_some_and(|a| {
                    a.defer_album_end_for_skip(self.token, &self.grant, self.generation, ClockStamp::now())
                });
                if defer {
                    // The original command is already queued. Let the same
                    // worker consume it normally; do not send or retarget it.
                    return Ok(Some(self));
                }
                return self.advance(s);
            }
        };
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
            if a.clock.as_ref().is_some_and(|c| c.generation == self.generation && c.seen == seen) {
                a.settings = Some((self.generation, self.settings(mix), seen));
            }
            self.since = Instant::now();
        } else if a.latest_generation == Some(self.generation) && a.pending.is_none() {
            a.output_unknown = Some((self.generation, seen));
        }
        if self.since.elapsed() > Duration::from_secs(4) {
            return Err(denied());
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
                        a.reject_toggle(this.token, &this.grant, ticket, Instant::now())
                    });
                    if !matching { return Err(denied()); }
                }
                Ok(this)
            }
            Transport::Next | Transport::Previous => this.skip(s,ticket,was_paused),
            Transport::Player(change) => {
                // Re-read the pinned child and output, then recheck the exact pending
                // command and original grant. A queue receipt cannot change a mode.
                let PlaybackRead::State(Some((_,_,mix))) = this.player.truth()? else { return Ok(this); };
                this.verify_source()?;
                let live = s.lock().is_ok_and(|mut slot| slot.as_mut().is_some_and(|a|
                    a.transport_write_current(this.token, &this.grant, ticket, ClockStamp::now())));
                if live && change.admits(this.settings(mix)) {
                    match change {
                        // An unsupported setting does not justify killing a still
                        // valid session. Next poll reports the real old/new value.
                        SettingChange::Volume { to, .. } => { let _accepted = this.player.set_mixer("volume", json!(to))?; }
                        SettingChange::Mute { from } => { let _accepted = this.player.set_mixer("mute", json!(!from))?; }
                        SettingChange::Repeat { from } => this.plan.repeat = from.next(this.intent == PlaybackIntent::Album),
                        SettingChange::Shuffle { from } => {
                            use std::hash::BuildHasher;
                            let random = std::collections::hash_map::RandomState::new();
                            this.plan.set_shuffle(this.idx, !from, |idx| random.hash_one(idx));
                        }
                    }
                }
                Ok(this)
            }
            Transport::Seek(target) => {
                let token = this.token;
                let grant = &this.grant;
                let album = &this.album;
                let track = album.tracks.get(this.idx).ok_or_else(denied)?;
                let origin = this.player.seek(target, |clock| {
                    album.verify_source(&grant.root, track).is_ok()
                        && s.lock().is_ok_and(|mut slot| slot.as_mut().is_some_and(|a| {
                            a.seek_preflight_current(token, grant, ticket, clock, ClockStamp::now())
                        }))
                })?;
                if let Some(origin) = origin {
                    let mut slot = s.lock().map_err(|_| denied())?;
                    if let Some(a) = slot.as_mut() {
                        a.note_seek_accepted(token, grant, ticket, origin);
                    }
                }
                Ok(this)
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
                a.reject_skip_preflight(token, &self.grant, ticket, Instant::now()));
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
            token, grant, intent, album, idx, generation, player, plan, mix, since: Instant::now(),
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
}
