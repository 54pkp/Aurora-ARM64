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
    // A vanished selection must not silently become the next track at its
    // old index. Previous and next skip any missing neighbours.
    let index = queue
        .iter()
        .position(|track| track.rel == selected)
        .ok_or_else(denied)?;
    Ok((queue, index))
}

impl Album {
    fn file(&self, track: &Track) -> io::Result<File> {
        let mut dir = self.dir.try_clone()?;
        let mut parts = track.rel.components().peekable();
        while let Some(c) = parts.next() {
            let Component::Normal(n) = c else {
                return Err(denied());
            };
            if parts.peek().is_some() {
                dir = open_at(&dir, n, true)?;
            } else {
                let f = open_at(&dir, n, false)?;
                let m = f.metadata()?;
                if !m.is_file() || m.len() == 0 || stamp(&m) != track.stamp {
                    return Err(denied());
                }
                // Check file type with O_PATH before opening it for input; a replaced device node
                // must never receive an open, nor can a symlink change this pinned inode.
                let readable = File::open(format!("/proc/self/fd/{}", f.as_raw_fd()))?;
                return if stamp(&readable.metadata()?) == track.stamp {
                    Ok(readable)
                } else {
                    Err(denied())
                };
            }
        }
        Err(denied())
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
struct Player {
    child: Process,
    ipc: BufReader<UnixStream>,
    serial: u64,
}
impl Player {
    fn start(f: File, fmt: &'static str, s: &Shared, token: u64) -> io::Result<Self> {
        let live = || current(s, token);
        if !live() {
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
        ])
        .arg(format!("--demuxer-lavf-format={fmt}"))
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
        player.pause(false)?;
        Ok(player)
    }
    fn rpc(&mut self, command: Value) -> io::Result<Option<Value>> {
        self.serial = self.serial.checked_add(1).ok_or_else(denied)?;
        let mut bytes = serde_json::to_vec(&json!({"command":command,"request_id":self.serial}))
            .map_err(|_| denied())?;
        bytes.push(b'\n');
        self.ipc.get_mut().write_all(&bytes)?;
        for _ in 0..64 {
            let mut line = Vec::new();
            let n = (&mut self.ipc).take(32769).read_until(b'\n', &mut line)?;
            if n == 0 || n > 32768 || line.last() != Some(&b'\n') {
                return Err(denied());
            }
            let msg: Value = serde_json::from_slice(&line).map_err(|_| denied())?;
            if msg.get("request_id").and_then(Value::as_u64) != Some(self.serial) {
                continue;
            }
            return Ok(
                (msg.get("error").and_then(Value::as_str) == Some("success"))
                    .then(|| msg.get("data").cloned().unwrap_or(Value::Null)),
            );
        }
        Err(denied())
    }
    fn get(&mut self, name: &str) -> io::Result<Value> {
        Ok(self
            .rpc(json!(["get_property", name]))?
            .unwrap_or(Value::Null))
    }
    fn pause(&mut self, on: bool) -> io::Result<()> {
        self.rpc(json!(["set_property", "pause", on]))?
            .map(|_| ())
            .ok_or_else(denied)
    }
    fn truth(&mut self) -> io::Result<Option<bool>> {
        if self.child.0.try_wait()?.is_some() {
            return Err(denied());
        }
        if self.get("path")?.as_str() != Some("fd://0")
            || self.get("current-ao")?.as_str() != Some("pipewire")
            || !audio_output(&self.get("audio-out-params")?)
        {
            return Ok(None);
        }
        Ok(self.get("pause")?.as_bool())
    }
}
struct Playing {
    token: u64,
    app: u32,
    album: Album,
    idx: usize,
    generation: u64,
    player: Player,
    since: Instant,
}
impl Playing {
    fn start(
        s: &Shared,
        token: u64,
        g: &Grant,
        rel: &Path,
        shown: &local::soundtrack::SoundtrackAlbum,
    ) -> io::Result<Self> {
        if shown.root_dir != g.root {
            return Err(denied());
        }
        let Album { dir, tracks } = scan(&g.root, || current(s, token))?;
        let (tracks, idx) = presented_queue(tracks, shown, rel)?;
        let album = Album { dir, tracks };
        Self::select(s, token, g.app_id, album, idx)
    }
    fn select(s: &Shared, token: u64, app: u32, album: Album, idx: usize) -> io::Result<Self> {
        let track = album.tracks.get(idx).ok_or_else(denied)?;
        let f = album.file(track)?;
        let generation = next_id().ok_or_else(denied)?;
        let player = Player::start(f, track.format, s, token)?;
        Ok(Self {
            token,
            app,
            album,
            idx,
            generation,
            player,
            since: Instant::now(),
        })
    }
    fn update(&mut self, s: &Shared) -> io::Result<()> {
        let paused = self.player.truth()?;
        let mut v = s.lock().map_err(|_| denied())?;
        let a = v
            .as_mut()
            .filter(|a| a.token == self.token)
            .ok_or_else(denied)?;
        a.view = paused.map(|paused| {
            (
                Snapshot {
                    app_id: self.app,
                    title: self.album.tracks[self.idx].title.clone(),
                    paused,
                    can_next: self.idx + 1 < self.album.tracks.len(),
                    can_previous: self.idx > 0,
                    generation: self.generation,
                },
                Instant::now(),
            )
        });
        if paused.is_some() {
            self.since = Instant::now();
        }
        if self.since.elapsed() > Duration::from_secs(4) {
            return Err(denied());
        }
        Ok(())
    }
    fn cmd(self, s: &Shared, generation: u64, action: Transport) -> io::Result<Self> {
        let mut this = self;
        if generation != this.generation {
            return Ok(this);
        }
        {
            let mut slot = s.lock().map_err(|_| denied())?;
            let a = slot
                .as_mut()
                .filter(|a| a.token == this.token)
                .ok_or_else(denied)?;
            if !a
                .view
                .as_ref()
                .is_some_and(|(v, t)| t.elapsed() <= FRESH && admitted(v, generation, action))
            {
                return Ok(this);
            }
            // A pending pause is not success. Retain the last confirmed pause state until readback;
            // retiring a track, however, must immediately retire its presentation/controls.
            if matches!(action, Transport::Next | Transport::Previous) {
                a.view = None;
            }
        }
        match action {
            Transport::Pause | Transport::Resume => {
                this.player.pause(action == Transport::Pause)?;
                Ok(this)
            }
            Transport::Next | Transport::Previous => {
                let idx = if action == Transport::Next {
                    this.idx.checked_add(1)
                } else {
                    this.idx.checked_sub(1)
                }
                .ok_or_else(denied)?;
                drop(this.player);
                Self::select(s, this.token, this.app, this.album, idx)
            }
            Transport::Stop => Err(denied()),
        }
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
            Ok(Request::Play(t, g, rel, shown)) if current(&s, t) => {
                drop(playing.take());
                match Playing::start(&s, t, &g, &rel, &shown) {
                    Ok(p) => playing = Some(p),
                    Err(_) => retire(&s, t),
                }
            }
            Ok(Request::Command(t, v, act))
                if playing.as_ref().is_some_and(|p| p.token == t) && current(&s, t) =>
            {
                if let Some(p) = playing.take() {
                    match p.cmd(&s, v, act) {
                        Ok(p) => playing = Some(p),
                        Err(_) => retire(&s, t),
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
            _ => {}
        }
        if let Some(p) = playing.as_mut()
            && (!current(&s, p.token) || p.update(&s).is_err())
        {
            retire(&s, p.token);
            playing = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let (queue, selected) = presented_queue(scan_rows(), &shown, Path::new(paths[2])).unwrap();
        assert_eq!(selected, 1);
        assert_eq!(queue.iter().map(|t| t.rel.as_path()).collect::<Vec<_>>(),
            [Path::new(paths[0]), Path::new(paths[2]), Path::new(paths[3])]);
        assert!(presented_queue(scan_rows(), &shown, Path::new(paths[1])).is_err());
        assert!(presented_queue(scan_rows(), &shown, Path::new("new.wav")).is_err());
        shown.tracks[2].size_bytes += 1;
        assert!(presented_queue(scan_rows(), &shown, Path::new(paths[2])).is_err());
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
        assert!(a.file(&a.tracks[0]).is_ok());
        let moved = album.join("old-data");
        fs::rename(&track, &moved).unwrap();
        symlink(&moved, &track).unwrap();
        assert!(a.file(&a.tracks[0]).is_err());
        fs::remove_file(&track).unwrap();
        fs::write(&track, b"other").unwrap();
        assert!(a.file(&a.tracks[0]).is_err());
    }
}
