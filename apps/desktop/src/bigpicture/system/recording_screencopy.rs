//! Linux display-only recording. No capture request is issued during discovery.
//! Each user-enabled capture owns one connection, one bounded SHM allocation
//! and one encoder. Empty/locked/unsupported outputs fail rather than trying
//! PipeWire, a camera, another session or a different screen mid-recording.
use super::{CaptureGrant, ReplayLedger, RecordingQuality, VideoEncoder, LIVE_SEGMENT_SECS, media_command};
use std::{fs::File, io::{self, Read, Write}, os::{fd::{AsFd, AsRawFd, RawFd}, unix::fs::FileExt},
    path::{Path, PathBuf}, process::{Child, Stdio}, sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc},
    thread::{self, JoinHandle}, time::{Duration, Instant, SystemTime}};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    protocol::{wl_buffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool}};
use wayland_protocols_wlr::screencopy::v1::client::{zwlr_screencopy_frame_v1 as frame,
    zwlr_screencopy_manager_v1 as manager};

const FPS: u32 = 30;
const TICK: Duration = Duration::from_millis(20);
const TIMEOUT: Duration = Duration::from_secs(3);
const MAX_FRAME: usize = 128 * 1024 * 1024;
type Result<T> = io::Result<T>;

pub(super) enum Target { Manual(PathBuf), Ring(PathBuf, Arc<ReplayLedger>) }
impl Target {fn replay(&self)->Option<&Arc<ReplayLedger>>{match self{Self::Ring(_,ledger)=>Some(ledger),_=>None}}}

/// Probe with synthetic pixels, not a capture. An encoder in `-encoders` (notably
/// V4L2) can be compiled in without a usable device. Fall through in that case.
pub(super) fn probe_encoder(path: &Path) -> Option<VideoEncoder> {
    let list = tempfile::tempfile().ok()?;
    let mut query = media_command(path);
    query.args(["-hide_banner", "-encoders"]).stdin(Stdio::null())
        .stdout(list.try_clone().ok()?).stderr(Stdio::null());
    if !finish_child(&mut query.spawn().ok()?, TIMEOUT) { return None; }
    let size = list.metadata().ok()?.len().min(1024*1024) as usize;
    let mut bytes = vec![0u8; size]; list.read_exact_at(&mut bytes, 0).ok()?;
    let list = String::from_utf8_lossy(&bytes);
    VideoEncoder::candidates(&list).find(|e| {
        let mut cmd = media_command(path);
        cmd.args(["-hide_banner", "-v", "error", "-nostdin", "-f", "rawvideo",
            "-pix_fmt", "yuv420p", "-s", "64x64", "-i", "pipe:0", "-frames:v", "1",
            "-c:v", e.name(), "-f", "null", "-"]);
        let Ok(mut child) = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
            else { return false; };
        let written = child.stdin.take().is_some_and(|mut s| {
            let fd = s.as_raw_fd();
            set_nonblock(fd).and_then(|_| write_frame(&[128; 6144], 6144, 6144,
                &AtomicBool::new(false), |data| s.write(data), || poll(fd, libc::POLLOUT).map(|_| ()))).is_ok()
        });
        let ok = finish_child(&mut child, TIMEOUT);
        written && ok
    })
}

fn finish_child(child: &mut Child, wait: Duration) -> bool {
    drop(child.stdin.take());
    let until = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.success(),
            Ok(None) if Instant::now() < until => thread::sleep(TICK),
            Err(e) if e.kind() == io::ErrorKind::Interrupted && Instant::now() < until => continue,
            _ => { super::terminate_and_reap(child); return false; }
        }
    }
}

pub(super) struct Capture { stop: Arc<AtomicBool>, worker: Option<JoinHandle<Result<()>>>, finalized: Option<bool> }
impl Capture {
    pub(super) fn start(path: &Path, encoder: VideoEncoder, quality: RecordingQuality, target: Target, grant:CaptureGrant) -> Result<Self> {
        if !grant.valid(){return Err(cancelled());}
        let stop = Arc::new(AtomicBool::new(false)); let flag = stop.clone();
        let (ready, rx) = mpsc::sync_channel(1); let bin=path.to_owned();
        let worker = thread::Builder::new().name("aurora-rec-screencopy".into())
            .spawn(move || record(&flag, &bin, encoder, quality, target, ready, &grant))?;
        let mut handle = Self { stop, worker: Some(worker), finalized: None };
        // Do not acknowledge capture until the compositor granted a frame and FFmpeg accepted it.
        if rx.recv_timeout(TIMEOUT + TICK).is_err() {
            handle.finish(); return Err(io::Error::other("native recording unavailable"));
        }
        Ok(handle)
    }
    pub(super) fn running(&self) -> bool { self.worker.as_ref().is_some_and(|h| !h.is_finished()) }
    pub(super) fn finish(&mut self) -> bool {
        self.stop.store(true, Ordering::Release);
        *self.finalized.get_or_insert_with(|| self.worker.take().is_some_and(|h| h.join().is_ok_and(|s| s.is_ok())))
    }
}
impl Drop for Capture { fn drop(&mut self) { self.finish(); } }

fn cancelled() -> io::Error { io::Error::new(io::ErrorKind::Interrupted, "recording stopped") }
fn check(stop: &AtomicBool, deadline: Instant) -> Result<()> {
    if stop.load(Ordering::Acquire) { Err(cancelled()) }
    else if Instant::now() >= deadline { Err(io::ErrorKind::TimedOut.into()) } else { Ok(()) }
}
fn set_nonblock(fd: RawFd) -> Result<()> {
    // SAFETY: an owned, live descriptor; only its status flags are modified.
    let old = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if old < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, old | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn poll(fd: RawFd, events: i16) -> Result<i16> {
    let mut p = libc::pollfd { fd, events, revents: 0 };
    // SAFETY: one valid mutable pollfd; bounded waits keep stop responsive.
    if unsafe { libc::poll(&mut p, 1, TICK.as_millis() as i32) } < 0 {
        let e=io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted { return Err(e); }
        return Ok(0);
    }
    if p.revents & (libc::POLLERR|libc::POLLHUP|libc::POLLNVAL) != 0 {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(p.revents)
}
// Submit whole frames: honoring a stop between rows feeds FFmpeg a truncated
// rawvideo packet at EOF. Once a frame starts, drain it with ONE bounded
// deadline (not a fresh timeout for every padded screen row).
fn write_frame(pixels: &[u8], stride: usize, row: usize, stop: &AtomicBool,
    mut write: impl FnMut(&[u8]) -> Result<usize>, mut writable: impl FnMut() -> Result<()>) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    check(stop, deadline)?;
    if row == 0 || row > stride || pixels.is_empty() || pixels.len() % stride != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for padded in pixels.chunks_exact(stride) {
        let mut src = &padded[..row];
        while !src.is_empty() {
            if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
            match write(src) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => src = &src[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {},
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => writable()?,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Spec { format: wl_shm::Format, width: u32, height: u32, stride: u32 }
impl Spec {
    fn pix_fmt(self) -> Result<&'static str> {
        if !cfg!(target_endian = "little") { return Err(io::Error::other("unsupported endianness")); }
        match self.format { wl_shm::Format::Argb8888 => Ok("bgra"), wl_shm::Format::Xrgb8888 => Ok("bgr0"),
            wl_shm::Format::Abgr8888 => Ok("rgba"), wl_shm::Format::Xbgr8888 => Ok("rgb0"),
            _ => Err(io::Error::other("unsupported screencopy format")) }
    }
    fn size(self) -> Result<usize> {
        if self.width == 0 || self.height == 0 || self.width>16384 || self.height>16384
            || self.stride<self.width*4 { return Err(io::Error::other("invalid screencopy geometry")); }
        (self.stride as usize).checked_mul(self.height as usize).filter(|&n| n <= MAX_FRAME)
            .ok_or_else(|| io::Error::other("invalid screencopy stride"))
    }
}
struct Output {
    global: u32, object: Option<wl_output::WlOutput>, name: String, current: bool,
    transform: wl_output::Transform,
}
impl Default for Output {
    fn default() -> Self {
        Self { global: 0, object: None, name: String::new(), current: false,
            transform: wl_output::Transform::Normal }
    }
}
impl Output {
    fn set_transform(&mut self, transform: wl_output::Transform) -> bool {
        std::mem::replace(&mut self.transform, transform) != transform
    }
}
#[derive(Default)]
struct State {
    outputs: Vec<Output>, selected: Option<u32>, shm: Option<wl_shm::WlShm>,
    manager: Option<manager::ZwlrScreencopyManagerV1>, syncs: u32,
    spec: Option<Spec>, invert: bool, ready: bool, failed: bool, selected_removed: bool, transform_changed: bool,
}
impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(s:&mut Self,r:&wl_registry::WlRegistry,e:wl_registry::Event,_:&(),_:&Connection,q:&QueueHandle<Self>) {
        match e {
            wl_registry::Event::Global { name, interface, version } if version>=1 => match interface.as_str() {
                "wl_shm" if s.shm.is_none() => s.shm=Some(r.bind(name,1,q,())),
                // v1 offers exactly one shared-memory layout and uses ready/failed as the copy fence.
                "zwlr_screencopy_manager_v1" if s.manager.is_none() => s.manager=Some(r.bind(name,1,q,())),
                "wl_output" => {
                    let o=r.bind(name,version.min(4),q,name);
                    s.outputs.push(Output{ global:name,object:Some(o),..Default::default() });
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if s.selected==Some(name) { s.selected_removed=true; }
                s.outputs.retain(|o| o.global!=name);
            },
            _=>{}
        }
    }
}
impl Dispatch<wl_output::WlOutput,u32> for State {
    fn event(s:&mut Self,_:&wl_output::WlOutput,e:wl_output::Event,id:&u32,_:&Connection,_:&QueueHandle<Self>) {
        let Some(o)=s.outputs.iter_mut().find(|o|o.global==*id) else {return;};
        match e {
            wl_output::Event::Geometry{transform:WEnum::Value(t),..} => {
                // Latch even if another geometry event restores the old value in
                // this dispatch batch: intermediate buffers may already be in flight.
                s.transform_changed |= o.set_transform(t) && s.selected == Some(*id);
            }
            wl_output::Event::Name{name} => {if s.selected==Some(*id)&&o.name!=name{s.selected_removed=true;}o.name=name;}
            wl_output::Event::Mode{flags:WEnum::Value(f),..} if f.contains(wl_output::Mode::Current) => o.current=true,
            _=>{}
        }
    }
}
impl Dispatch<wl_callback::WlCallback,()> for State {
    fn event(s:&mut Self,_:&wl_callback::WlCallback,_:wl_callback::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {s.syncs+=1;}
}
wayland_client::delegate_noop!(State: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(State: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(State: ignore manager::ZwlrScreencopyManagerV1);
impl Dispatch<frame::ZwlrScreencopyFrameV1,()> for State {
    fn event(s:&mut Self,_:&frame::ZwlrScreencopyFrameV1,e:frame::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {
        match e {
            frame::Event::Buffer{format:WEnum::Value(format),width,height,stride} => {
                s.spec=Some(Spec{format,width,height,stride});
            }
            frame::Event::Flags{flags} => s.invert=match flags {
                WEnum::Value(f)=>f.contains(frame::Flags::YInvert),WEnum::Unknown(n)=>n&1!=0},
            frame::Event::Ready{..}=>s.ready=true,
            frame::Event::Failed=>s.failed=true,
            _=>{}
        }
    }
}

fn pump(conn:&Connection,q:&mut EventQueue<State>,s:&mut State,stop:&AtomicBool, grant:&CaptureGrant,
        done:impl Fn(&State)->bool) -> Result<()> {
    use wayland_client::backend::WaylandError;
    let deadline=Instant::now()+TIMEOUT;
    loop {
        check(stop,deadline)?;
        if !grant.valid(){return Err(cancelled());}
        q.dispatch_pending(s).map_err(io::Error::other)?;
        if s.transform_changed { return Err(cancelled()); }
        if s.failed {return Err(io::Error::other("display denied or interrupted capture"));}
        if s.selected_removed { return Err(cancelled()); }
        if done(s) { return Ok(()); }
        let mut interest=libc::POLLIN;
        match conn.flush() {
            Ok(())=>{},
            Err(WaylandError::Io(e)) if e.kind()==io::ErrorKind::WouldBlock=>interest|=libc::POLLOUT,
            Err(e)=>return Err(io::Error::other(e)),
        }
        let Some(read)=q.prepare_read() else { continue; };
        if poll(conn.as_fd().as_raw_fd(),interest)? & libc::POLLIN !=0 {
            match read.read() {
                Ok(_)=>{},
                Err(WaylandError::Io(e)) if matches!(e.kind(),io::ErrorKind::WouldBlock|io::ErrorKind::Interrupted)=>{},
                Err(e)=>return Err(io::Error::other(e)),
            }
        }
    }
}
struct Shared {
    spec: Spec, file: File, pool: wl_shm_pool::WlShmPool, buffer: wl_buffer::WlBuffer, pixels: Vec<u8>
}
impl Shared {
    fn new(shm:&wl_shm::WlShm,q:&QueueHandle<State>,spec:Spec)->Result<Self>{
        let n=spec.size()?; spec.pix_fmt()?;
        let file=tempfile::tempfile()?;
        file.set_len(n as u64)?;
        let pool=shm.create_pool(file.as_fd(),n as i32,q,());
        let buffer=pool.create_buffer(0,spec.width as i32,spec.height as i32,spec.stride as i32,spec.format,q,());
        Ok(Self{spec,file,pool,buffer,pixels:vec![0;n]})
    }
    fn feed(&mut self,out:&mut std::process::ChildStdin,stop:&AtomicBool)->Result<()> {
        self.file.read_exact_at(&mut self.pixels,0)?;
        let row=self.spec.width as usize*4;
        let fd = out.as_raw_fd();
        write_frame(&self.pixels, self.spec.stride as usize, row, stop, |data| out.write(data),
            || poll(fd, libc::POLLOUT).map(|_| ()))
    }
}
impl Drop for Shared {fn drop(&mut self){self.buffer.destroy();self.pool.destroy();}}

// Screencopy flags describe raw buffer rows; wl_output geometry is a
// separate transform. Apply the raw vflip before orienting, then pad.
fn capture_filter(invert: bool, transform: wl_output::Transform) -> Result<String> {
    use wl_output::Transform::*;
    let orient = match transform {
        Normal => "", _90 => "transpose=2,", _180 => "hflip,vflip,", _270 => "transpose=1,",
        Flipped => "hflip,", Flipped90 => "hflip,transpose=2,",
        Flipped180 => "vflip,", Flipped270 => "hflip,transpose=1,",
        _ => return Err(io::Error::other("unsupported output transform")),
    };
    Ok(format!("{}{orient}pad=ceil(iw/2)*2:ceil(ih/2)*2", if invert { "vflip," } else { "" }))
}

fn ffmpeg_args(spec:Spec,invert:bool,transform:wl_output::Transform,encoder:VideoEncoder,quality:RecordingQuality,target:&Target)
    -> Result<Vec<std::ffi::OsString>> {
    let mut args=Vec::<std::ffi::OsString>::new();
    let mut add=|v:&[&str]|args.extend(v.iter().map(std::ffi::OsString::from));
    add(&["-hide_banner","-loglevel","error","-nostdin","-n","-protocol_whitelist","pipe",
        "-f","rawvideo","-pix_fmt",spec.pix_fmt()?,"-video_size",&format!("{}x{}",spec.width,spec.height),
        "-framerate",&FPS.to_string(),"-use_wallclock_as_timestamps","1","-i","pipe:0","-an","-map","0:v:0"]);
    add(&["-vf", &capture_filter(invert, transform)?]);
    add(&["-c:v",encoder.name(),"-pix_fmt","yuv420p"]);
    if target.replay().is_some(){add(&["-fps_mode","vfr","-bf","0"]);}else{add(&["-r",&FPS.to_string()]);}
    match encoder {
        VideoEncoder::X264=>add(&["-preset","ultrafast","-crf",quality.crf()]),
        _=>add(&["-b:v",&format!("{}k",quality.bitrate_kbps())]),
    }
    let out = match target {
        Target::Manual(out)=>{add(&["-f","matroska"]);out}
        Target::Ring(out,_)=>{
            // Append-only segment names and FFmpeg's close receipts on stdout.
            // No filename wrap/restart, and no guessed mtime for clipping.
            add(&["-force_key_frames",&format!("expr:gte(t,n_forced*{LIVE_SEGMENT_SECS})"),
                "-g",&(FPS*LIVE_SEGMENT_SECS).to_string(),"-f","segment","-segment_time",
                &LIVE_SEGMENT_SECS.to_string(),"-segment_start_number","0",
                "-segment_list","pipe:1","-segment_list_type","csv","-segment_list_size","0",
                "-segment_format","mpegts","-reset_timestamps","1"]);out
        }
    };
    args.push(out.as_os_str().to_owned());
    Ok(args)
}

fn read_segment_receipts(mut input:impl Read,ledger:&ReplayLedger){
    let mut chunk=[0u8;1024];let mut row=Vec::new();
    loop{match input.read(&mut chunk){
        Ok(0)=>{if !row.is_empty(){ledger.fail("Incomplete replay segment close receipt");}else{ledger.finish();}return;}
        Ok(n)=>for &byte in &chunk[..n]{
            if byte==b'\n'{
                let result=std::str::from_utf8(&row).map_err(|_|"Invalid replay close receipt").and_then(|line|ledger.append_closed(line));
                if let Err(e)=result{ledger.fail(e);return;}
                row.clear();
            }else{if row.len()>=4096{ledger.fail("Oversized replay close receipt");return;}row.push(byte);}
        },
        Err(e) if e.kind()==io::ErrorKind::Interrupted=>continue,
        Err(_)=>{ledger.fail("Replay close receipt stream interrupted");return;}
    }}
}

struct Encoder { child: Child, finalized: Option<bool>, receipts:Option<JoinHandle<()>> }
impl Encoder {
    fn start(path:&Path,spec:Spec,invert:bool,transform:wl_output::Transform,e:VideoEncoder,quality:RecordingQuality,t:&Target)->Result<Self>{
        let args=ffmpeg_args(spec,invert,transform,e,quality,t)?;
        let mut child=media_command(path).args(args).stdin(Stdio::piped())
            .stdout(if t.replay().is_some(){Stdio::piped()}else{Stdio::null()}).stderr(Stdio::null()).spawn()?;
        if let Err(e)=child.stdin.as_ref().ok_or_else(|| io::Error::other("missing pipe"))
            .and_then(|s|set_nonblock(s.as_raw_fd())) {
            super::terminate_and_reap(&mut child); return Err(e);
        }
        let receipts=if let Some(ledger)=t.replay(){
            let Some(stdout)=child.stdout.take() else{super::terminate_and_reap(&mut child);return Err(io::Error::other("missing segment close receipt pipe"));};
            let ledger=ledger.clone();
            match thread::Builder::new().name("aurora-rec-segment-receipts".into()).spawn(move||read_segment_receipts(stdout,&ledger)){
                Ok(worker)=>Some(worker),Err(e)=>{super::terminate_and_reap(&mut child);return Err(e);}
            }
        }else{None};
        Ok(Self{child, finalized: None,receipts})
    }
    fn finish(&mut self) -> bool {
        *self.finalized.get_or_insert_with(|| {
            let ok=finish_child(&mut self.child,TIMEOUT);
            let receipts=self.receipts.take().is_none_or(|h|h.join().is_ok());ok&&receipts
        })
    }
}
impl Drop for Encoder { fn drop(&mut self){self.finish();} }

fn record(stop:&AtomicBool,path:&Path,codec:VideoEncoder,quality:RecordingQuality,target:Target,
          ready:mpsc::SyncSender<()>, grant:&CaptureGrant) -> Result<()> {
    if !grant.valid(){return Err(cancelled());}
    let conn=Connection::connect_to_env().map_err(io::Error::other)?;
    let mut q=conn.new_event_queue::<State>();let qh=q.handle();let mut s=State::default();
    let display=conn.display(); let _registry=display.get_registry(&qh,());
    // Two bounded barriers: discover globals, then receive output names/modes.
    for seq in 1..=2 {display.sync(&qh,());pump(&conn,&mut q,&mut s,stop,grant,|s|s.syncs>=seq)?;}
    let mut scoped=s.outputs.iter().filter(|o|o.current && o.name==grant.scope.output);
    let output=scoped.next().ok_or_else(||io::Error::other("authorized output unavailable"))?;
    if scoped.next().is_some(){return Err(io::Error::other("authorized output ambiguous"));}
    let object=output.object.clone().ok_or_else(||io::Error::other("lost output"))?;
    let transform=output.transform;
    s.selected=Some(output.global);
    let mgr=s.manager.take().ok_or_else(||io::Error::other("no compositor screencopy grant"))?;
    let shm=s.shm.take().ok_or_else(||io::Error::other("no shared-memory protocol"))?;
    let mut shared:Option<Shared>=None;
    let mut encoder:Option<(Encoder,bool)>=None;
    let mut ready=Some(ready);
    let started = Instant::now();
    let mut frames = 0u64;
    let result=(|| {
        while !stop.load(Ordering::Acquire) && grant.valid() {
            if target.replay().is_some_and(|l|!l.healthy()){return Err(io::Error::other("replay close receipt timeline invalid"));}
            // Do not continue writing a manual file beyond the space admitted
            // for this recording. Already captured frames can still finalize.
            if let Target::Manual(path)=&target && std::fs::metadata(path).is_ok_and(|m|m.len()>=grant.budget()) {break;}
            let next=Instant::now()+Duration::from_nanos(1_000_000_000/FPS as u64);
            s.spec=None;s.ready=false;s.invert=false;
            if !grant.valid(){break;}
            let frame=mgr.capture_output(0,&object,&qh,());
            pump(&conn,&mut q,&mut s,stop,grant,|s|s.spec.is_some())?;
            let spec=s.spec.ok_or_else(||io::Error::other("missing shared-memory format"))?;
            if shared.is_none(){shared=Some(Shared::new(&shm,&qh,spec)?);}
            let bytes=shared.as_mut().ok_or_else(||io::Error::other("no frame storage"))?;
            if bytes.spec!=spec{return Err(io::Error::other("capture output changed layout"));}
            if !grant.valid(){frame.destroy();break;}
            frame.copy(&bytes.buffer);
            pump(&conn,&mut q,&mut s,stop,grant,|s|s.ready)?;
            // Protocol v1 ready is the read fence. Finish reading/feeding all
            // bytes before requesting the next frame on the very same storage.
            let captured_at=Instant::now();let captured_wall=SystemTime::now();
            frame.destroy();
            // Ready is the compositor read fence. Do not feed a frame that
            // arrived after scope revocation, expiry or a changed output.
            if !grant.valid(){break;}
            if encoder.is_none(){
                encoder=Some((Encoder::start(path,spec,s.invert,transform,codec,quality,&target)?, s.invert));
                // The initial frame preceded process startup. A rolling timeline
                // begins on the next fresh ready fence, not a stale buffered image.
                if target.replay().is_some(){continue;}
            }
            let (enc,flip)=encoder.as_mut().ok_or_else(||io::Error::other("no encoder"))?;
            if *flip!=s.invert {return Err(io::Error::other("capture orientation changed"));}
            let out=enc.child.stdin.as_mut().ok_or_else(||io::Error::other("encoder pipe closed"))?;
            if !grant.valid(){break;}
            bytes.feed(out,stop)?;
            if let Some(ledger)=target.replay(){ledger.note_frame(captured_at,captured_wall).map_err(io::Error::other)?;}
            frames = frames.saturating_add(1);
            if enc.child.try_wait()?.is_some(){return Err(io::Error::other("encoder stopped"));}
            if let Some(ack)=ready.take(){ack.send(()).map_err(io::Error::other)?;}
            if let Some(delay)=next.checked_duration_since(Instant::now()) {thread::sleep(delay);}
        }
        Ok(())
    })();
    let flushed=encoder.as_mut().is_some_and(|(enc,_)|enc.finish());
    let end = capture_end(result, stop.load(Ordering::Acquire) || !grant.valid(), s.selected_removed || s.transform_changed, ready.is_none(), flushed);
    if let Some(ledger)=target.replay(){if end.is_err(){ledger.fail("Replay capture ended unsuccessfully");}else{ledger.finish();}}
    if let Err(err) = &end {
        tracing::warn!(codec = codec.name(), frames, elapsed_ms = ?started.elapsed().as_millis(),
            kind = ?err.kind(), finalized = flushed, "native recording interrupted");
    }
    end
}

// Output removal or transform change ends this segment; never mix orientations or outputs.
// A missing first frame, capture denial or failed muxer is not a success.
fn capture_end(result: Result<()>, stop: bool, output_ended: bool, first_frame: bool, flushed: bool) -> Result<()> {
    let expected = result.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::Interrupted)
        && (stop || output_ended);
    if !expected { result?; }
    if !first_frame || !flushed { return Err(io::Error::other("encoder did not finalize video")); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spec(format:wl_shm::Format)->Spec{Spec{format,width:640,height:480,stride:640*4+8}}
    #[test] fn geometry_pixel_order_flip_and_bounded_mux() {
        for (fmt,name) in [(wl_shm::Format::Argb8888,"bgra"),(wl_shm::Format::Abgr8888,"rgba"),
            (wl_shm::Format::Xrgb8888,"bgr0"),(wl_shm::Format::Xbgr8888,"rgb0")] {
            let desc=spec(fmt);assert_eq!(desc.pix_fmt().unwrap(),name);
            assert_eq!(desc.size().unwrap(),(640*4+8)*480);
            for flip in [false,true] {
                let args=ffmpeg_args(desc,flip,wl_output::Transform::Normal,VideoEncoder::X264,RecordingQuality::Medium,
                    &Target::Ring("ring_%06d.ts".into(),Arc::new(ReplayLedger::new(PathBuf::new(),"ring_1_".into())))).unwrap();
                let args:Vec<_>=args.iter().map(|s|s.to_str().unwrap()).collect();
                assert!(args.windows(2).any(|p|p==["-pix_fmt",name]));
                assert!(args.windows(2).any(|p|p==["-segment_time","2"]));
                assert!(args.windows(2).any(|p|p==["-segment_list","pipe:1"]));
                assert!(!args.iter().any(|s|*s=="-segment_wrap"));
                assert!(args.windows(2).any(|p|p==["-fps_mode","vfr"]));
                assert!(args.iter().any(|s|*s=="-n"));assert!(args.iter().any(|s|*s=="-an"));
                assert_eq!(args.iter().any(|s|s.starts_with("vflip")),flip);
            }
        }
        assert!(Spec{stride:200,..spec(wl_shm::Format::Argb8888)}.size().is_err());
        assert!(Spec{stride:u32::MAX,..spec(wl_shm::Format::Argb8888)}.size().is_err());
    }
    #[test]
    fn geometry_transition_only_ends_a_finalizable_segment() {
        use wl_output::Transform::{Normal, _90};
        let mut out = Output::default();
        assert!(!out.set_transform(Normal));
        assert!(out.set_transform(_90));
        assert!(!out.set_transform(_90));
        assert_eq!(out.transform, _90);
        let changed = out.set_transform(Normal);
        assert!(capture_end(Err(cancelled()), false, changed, true, true).is_ok());
        assert!(capture_end(Err(cancelled()), false, changed, false, true).is_err());
        assert!(capture_end(Err(cancelled()), false, changed, true, false).is_err());
    }

    #[test]
    fn portrait_frame_args_all_transforms_and_raw_row_orders() {
        use wl_output::Transform::*;
        let desc = Spec {format: wl_shm::Format::Xrgb8888, width:1080, height:1920, stride:4320};
        for (t, chain) in [(Normal,""), (_90,"transpose=2,"), (_180,"hflip,vflip,"),
            (_270,"transpose=1,"), (Flipped,"hflip,"), (Flipped90,"hflip,transpose=2,"),
            (Flipped180,"vflip,"), (Flipped270,"hflip,transpose=1,")] {
            for invert in [false,true] {
                let args=ffmpeg_args(desc,invert,t,VideoEncoder::X264,RecordingQuality::Medium,
                    &Target::Manual("synthetic.mkv".into())).unwrap();
                let strings:Vec<_>=args.iter().map(|s|s.to_str().unwrap()).collect();
                assert!(strings.windows(2).any(|p|p==["-video_size","1080x1920"]));
                let vf=strings.windows(2).find(|p|p[0]=="-vf").unwrap()[1];
                let rows=if invert {"vflip,"} else {""};
                assert_eq!(vf,format!("{rows}{chain}pad=ceil(iw/2)*2:ceil(ih/2)*2"));
            }
        }
    }

    #[test]
    fn removal_or_stop_only_accepts_finalized_recording_with_a_frame() {
        assert!(capture_end(Err(cancelled()), false, true, true, true).is_ok());
        assert!(capture_end(Err(cancelled()), true, false, true, true).is_ok());
        assert!(capture_end(Err(cancelled()), false, true, false, true).is_err());
        assert!(capture_end(Err(cancelled()), false, true, true, false).is_err());
        assert!(capture_end(Err(io::ErrorKind::PermissionDenied.into()), false, true, true, true).is_err());
        assert!(capture_end(Err(cancelled()), false, false, true, true).is_err());
    }

    #[test]
    fn stop_does_not_truncate_a_started_padded_frame() {
        let stop = AtomicBool::new(false);
        let mut bytes = Vec::new();
        write_frame(&[1,2,0,3,4,0], 3, 2, &stop, |src| {
            bytes.push(src[0]); stop.store(true, Ordering::Release); Ok(1)
        }, || Ok(())).unwrap();
        assert_eq!(bytes, [1,2,3,4]);
        assert_eq!(write_frame(&[5,6], 2, 2, &stop, |_| panic!(), || Ok(())).unwrap_err().kind(),
            io::ErrorKind::Interrupted);
    }

    #[test] fn encoder_eof_flush_and_stalled_encoder_are_both_reaped() {
        let sh=Path::new("/bin/sh");
        let mut flush=media_command(sh).args(["-c","read unused || exit 0"])
            .stdin(Stdio::piped()).spawn().unwrap();
        assert!(finish_child(&mut flush,TIMEOUT));assert!(flush.try_wait().unwrap().is_some());
        let mut stuck=media_command(sh).args(["-c","exec sleep 30"]).spawn().unwrap();
        assert!(!finish_child(&mut stuck,Duration::from_millis(1)));
        assert!(stuck.try_wait().unwrap().is_some());
    }
}
