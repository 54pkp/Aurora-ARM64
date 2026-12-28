//! Local recording of an explicitly approved managed game surface.
//! The transport is the private v1 compositor game stream; there is no
//! output, desktop, window-title, portal, microphone, or default-sink fallback.
use super::{CaptureGrant, LIVE_SEGMENT_SECS, RecordingQuality, ReplayLedger, VideoEncoder, media_command};
use crate::bigpicture::system::recording_audio::{self, GameAudio};
use crate::odin_sway::game_capture::{AR24, GameFrame, GameFrames, XR24, open_game_frames};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{fd::{AsRawFd, FromRawFd, OwnedFd, RawFd}, unix::{fs::FileExt, process::CommandExt}},
    path::{Path, PathBuf}, process::{Child, Stdio},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering}},
    thread::{self, JoinHandle}, time::{Duration, Instant},
};

const FPS: u32 = 30;
const TICK: Duration = Duration::from_millis(20);
const TIMEOUT: Duration = Duration::from_secs(3);
const STARTUP: Duration = Duration::from_secs(14);
const FRESH_NS: u64 = 150_000_000;
const MAX_FRAME: usize = 128 * 1024 * 1024;
const MAX_PCM_BYTES: usize = 48_000 * 4 / 10;
type Result<T> = io::Result<T>;

pub(super) enum Target { Manual(PathBuf), Ring(PathBuf, Arc<ReplayLedger>) }
impl Target {
    fn replay(&self)->Option<&Arc<ReplayLedger>>{match self{Self::Ring(_,ledger)=>Some(ledger),_=>None}}
    fn directory(&self)->Option<&Path>{match self{Self::Manual(p)|Self::Ring(p,_)=>p.parent()}}
}

fn encoders(path: &Path) -> Option<Vec<VideoEncoder>> {
    let list=tempfile::tempfile().ok()?;
    let mut query=media_command(path);
    query.args(["-hide_banner","-encoders"]).stdin(Stdio::null())
        .stdout(list.try_clone().ok()?).stderr(Stdio::null());
    if !finish_child(&mut query.spawn().ok()?,TIMEOUT){return None;}
    let size=list.metadata().ok()?.len().min(1024*1024) as usize;
    let mut bytes=vec![0u8;size]; list.read_exact_at(&mut bytes,0).ok()?;
    Some(VideoEncoder::candidates(&String::from_utf8_lossy(&bytes)).collect())
}

// Discovery never opens a game or a hardware device. This is only a candidate
// hint; production runs a real encode + decode for the approved target size.
pub(super) fn probe_encoder(path: &Path) -> Option<VideoEncoder> {
    encoders(path)?.into_iter().next()
}
pub(super) fn probe_software_encoder(path:&Path)->Option<VideoEncoder>{
    encoders(path)?.into_iter().find(|e|*e!=VideoEncoder::V4l2)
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


pub(super) struct Capture {
    stop:Arc<AtomicBool>,ready:Arc<AtomicBool>,worker:Option<JoinHandle<Result<()>>>,
    finalized:Option<bool>,expects_audio:bool,
}
impl Capture {
    pub(super) fn start_pending(path:&Path, _encoder:VideoEncoder,quality:RecordingQuality,target:Target,grant:CaptureGrant)->Result<Self>{
        if !grant.valid(){return Err(cancelled());}
        let stop=Arc::new(AtomicBool::new(false));let flag=stop.clone();
        let ready=Arc::new(AtomicBool::new(false));let ack=ready.clone();
        let bin=path.to_owned();
        let expects_audio=grant.audio.is_some()||grant.audio_intent.is_some();
        let worker=thread::Builder::new().name("aurora-rec-game".into())
            .spawn(move||record(flag,&bin,quality,target,&ack,&grant))?;
        Ok(Self{stop,ready,worker:Some(worker),finalized:None,expects_audio})
    }
    pub(super) fn start(path:&Path,encoder:VideoEncoder,quality:RecordingQuality,target:Target,grant:CaptureGrant)->Result<Self>{
        let mut worker=Self::start_pending(path,encoder,quality,target,grant)?;
        let until=Instant::now()+STARTUP+TICK;
        while worker.running() && Instant::now()<until {
            if worker.ready(){return Ok(worker);}
            thread::sleep(TICK);
        }
        worker.finish();Err(io::Error::other("approved game recording unavailable"))
    }
    pub(super) fn audio_expected(&self)->bool{self.expects_audio}
    pub(super) fn ready(&self)->bool{self.ready.load(Ordering::Acquire)}
    pub(super) fn running(&self)->bool{self.worker.as_ref().is_some_and(|h|!h.is_finished())}
    pub(super) fn finish(&mut self)->bool{
        self.stop.store(true,Ordering::Release);
        *self.finalized.get_or_insert_with(||self.worker.take().is_some_and(|h|h.join().is_ok_and(|s|s.is_ok())))
    }
}
impl Drop for Capture {fn drop(&mut self){self.finish();}}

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
// The native codec roundtrip probe uses this same helper in production.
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
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => writable()?,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Spec { format:u32,width:u32,height:u32,stride:u32 }
impl Spec {
    fn of(frame:&GameFrame)->Self{Self{format:frame.format,width:frame.width,height:frame.height,stride:frame.stride}}
    fn pix_fmt(self)->Result<&'static str>{
        if !cfg!(target_endian="little"){return Err(io::Error::other("unsupported frame endianness"));}
        match self.format{XR24=>Ok("bgr0"),AR24=>Ok("bgra"),_=>Err(io::Error::other("unsupported game frame format"))}
    }
    fn row(self)->Result<usize>{
        if self.width==0 || self.height==0 || self.width>16384 || self.height>16384 ||
            self.stride<self.width*4 || self.stride%4!=0 {return Err(io::Error::other("invalid game frame geometry"));}
        Ok(self.width as usize*4)
    }
    fn size(self)->Result<usize>{
        self.pix_fmt()?; self.row()?;
        (self.stride as usize).checked_mul(self.height as usize).filter(|n|*n<=MAX_FRAME)
            .ok_or_else(||io::Error::other("game frame exceeds snapshot limit"))
    }
    fn geometry(self,other:Self)->bool{(self.format,self.width,self.height)==(other.format,other.width,other.height)}
}
#[derive(Default)]
struct FrameOrder(Option<(u64,u64,u64,u64)>);
impl FrameOrder {
    fn accept(&mut self, epoch:u64,seq:u64,commit:u64,pts:u64)->bool{
        if epoch==0||seq==0||commit==0||pts==0||self.0.is_some_and(|(e,s,c,p)|
            epoch!=e||seq<=s||commit<=c||pts<=p){return false;}
        self.0=Some((epoch,seq,commit,pts));true
    }
}
fn now_monotonic_ns()->Result<u64>{
    let mut value=libc::timespec{tv_sec:0,tv_nsec:0};
    // SAFETY: CLOCK_MONOTONIC and one initialized writable result.
    if unsafe{libc::clock_gettime(libc::CLOCK_MONOTONIC,&mut value)}!=0{return Err(io::Error::last_os_error());}
    Ok((value.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(value.tv_nsec as u64))
}
#[derive(Clone)]
struct GameStream(Arc<Mutex<GameFrames>>);
impl GameStream {
    fn is_live(&self)->bool{self.0.lock().is_ok_and(|game|game.is_live())}
    fn cancel(&self){if let Ok(game)=self.0.lock(){game.cancel();}}
    fn next_frame(&self)->Result<Option<GameFrame>>{
        self.0.lock().map_err(|_|io::Error::other("game stream unavailable"))?.next_frame(TICK)
    }
}
fn input_current(game:&GameStream,grant:&CaptureGrant,stop:&AtomicBool,pts:u64)->Result<()>{
    if stop.load(Ordering::Acquire)||!grant.valid()||!game.is_live(){return Err(cancelled());}
    if !now_monotonic_ns()?.checked_sub(pts).is_some_and(|age|age<=FRESH_NS) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct VerifiedCodec { encode:VideoEncoder, hardware_decode:bool }
fn target_roundtrip(
    path: &Path,
    spec: Spec,
    dir: &Path,
    grant: &CaptureGrant,
    stop: &AtomicBool,
    until: Instant,
    quality: RecordingQuality,
) -> Result<VerifiedCodec> {
    let available=encoders(path).ok_or_else(||io::Error::other("FFmpeg video encoders unavailable"))?;
    let attempt=|encoder:VideoEncoder, hard:bool|->Result<bool>{
        check(stop,until)?;
        if !grant.valid(){return Err(cancelled());}
        let (w,h)=(spec.width.next_multiple_of(2),spec.height.next_multiple_of(2));
        let bytes=spec.row()?.checked_mul(spec.height as usize).filter(|v|*v<=MAX_FRAME).ok_or(io::ErrorKind::InvalidData)?;
        let _=(w,h);
        let temp=tempfile::Builder::new().prefix(".codec-").tempdir_in(dir)?;
        let output=temp.path().join("roundtrip.mkv");
        let mut cmd=media_command(path);
        cmd.args(probe_encode_args(encoder, quality));
        let mut child=cmd.arg(&output).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let mut input=child.stdin.take().ok_or_else(||io::Error::other("codec probe input unavailable"))?;
        let fd=input.as_raw_fd();
        let sample=vec![128u8;bytes]; // bounded synthetic pixels; never game or desktop bytes
        let written=set_nonblock(fd).and_then(|_|{
            let mut send=|data:&[u8]|write_frame(data,data.len(),data.len(),stop,|b|input.write(b),||poll(fd,libc::POLLOUT).map(|_|()));
            send(&packet_header(Some(spec))?)?;
            for ms in [0,37,112] {check(stop,until)?;if !grant.valid(){return Err(cancelled());}
                send(&packet_prefix(ms,bytes))?;send(&sample)?;
            }
            Ok(())
        });
        drop(input);
        if written.is_err() || !grant.valid() || Instant::now()>=until {
            super::terminate_and_reap(&mut child); return Ok(false);
        }
        if !finish_child(&mut child, until.saturating_duration_since(Instant::now()).min(TIMEOUT)){return Ok(false);}
        let mut decode=media_command(path);
        decode.args(["-nostdin","-v","error","-xerror","-protocol_whitelist","file","-f","matroska"]);
        if hard{decode.args(["-c:v","h264_v4l2m2m"]);}
        decode.arg("-i").arg(&output).args(["-map","0:v:0","-an","-frames:v","3",
            "-f","framehash","-hash","sha256","pipe:1"]);
        let result=super::bounded_media_output(&mut decode,until.saturating_duration_since(Instant::now()).min(TIMEOUT));
        let decoded=result.is_some_and(|text|text.lines().filter(|line|
            !line.starts_with('#')&&line.rsplit(',').next().is_some_and(|hex|hex.trim().len()==64)
        ).count()==3);
        let Some(probe)=super::find_executable_in_path("ffprobe") else{return Ok(false)};
        let mut probe=media_command(&probe);
        probe.args(["-v","error","-protocol_whitelist","file","-f","matroska","-select_streams","v:0",
            "-show_entries","packet=pts_time","-of","csv=p=0"]).arg(&output);
        let times=super::bounded_media_output(&mut probe,until.saturating_duration_since(Instant::now()).min(TIMEOUT));
        Ok(decoded&&times.is_some_and(|text|{
            let pts:Vec<_>=text.lines().filter_map(|line|line.trim().parse::<f64>().ok()).map(|v|(v*1000.0).round() as i64).collect();
            pts.len()==3&&pts[1]-pts[0]==37&&pts[2]-pts[0]==112
        }))
    };
    for codec in available {
        check(stop,until)?;
        if codec==VideoEncoder::V4l2 {
            if attempt(codec,true)? {return Ok(VerifiedCodec{encode:codec,hardware_decode:true});}
            // A compiled encoder is not a usable hardware route. Keep capture
            // honestly on a codec which round-tripped at the same actual size.
            continue;
        }
        if attempt(codec,false)? {return Ok(VerifiedCodec{encode:codec,hardware_decode:false});}
    }
    Err(io::Error::other("no encoder/decoder roundtrip at approved game geometry"))
}

// Single-track streaming Matroska: timestamps are the source monotonic clock,
// not pipe arrival time. A common video origin also anchors the PCM fd3 stream.
// EBML uses an eight-byte size to keep bounded packet framing straightforward.
fn ebml_prefix(out:&mut Vec<u8>, id:u32, size:usize) {
    let bytes=id.to_be_bytes();
    out.extend_from_slice(&bytes[id.leading_zeros() as usize/8..]);
    out.extend_from_slice(&((1u64<<56)|size as u64).to_be_bytes());
}
fn element(out:&mut Vec<u8>,id:u32,data:&[u8]){
    ebml_prefix(out,id,data.len());out.extend_from_slice(data);
}
fn uint(out:&mut Vec<u8>,id:u32,value:u64){
    let b=value.to_be_bytes();let skip=(value.leading_zeros() as usize/8).min(7);
    element(out,id,&b[skip..]);
}
fn packet_header(spec:Option<Spec>)->Result<Vec<u8>>{
    let mut header=Vec::new();
    for (i,v) in [(0x4286,1),(0x42F7,1),(0x42F2,4),(0x42F3,8),(0x4287,4),(0x4285,2)]{uint(&mut header,i,v);}
    element(&mut header,0x4282,b"matroska");
    let mut stream=Vec::new();element(&mut stream,0x1A45DFA3,&header);
    stream.extend_from_slice(&[0x18,0x53,0x80,0x67,0x01,0xff,0xff,0xff,0xff,0xff,0xff,0xff]);
    let mut info=Vec::new();uint(&mut info,0x2AD7B1,1_000_000);
    element(&mut info,0x4D80,b"Aurora");element(&mut info,0x5741,b"Aurora");
    element(&mut stream,0x1549A966,&info);
    let mut track=Vec::new();uint(&mut track,0xD7,1);uint(&mut track,0x73C5,1);
    uint(&mut track,0x9C,0); // no lacing
    if let Some(spec)=spec {
        spec.size()?;uint(&mut track,0x83,1);
        element(&mut track,0x86,b"V_UNCOMPRESSED");
        let mut video=Vec::new();uint(&mut video,0xB0,spec.width.into());uint(&mut video,0xBA,spec.height.into());
        element(&mut video,0x2EB524,b"BGRA");element(&mut track,0xE0,&video);
    } else {
        uint(&mut track,0x83,2);element(&mut track,0x86,b"A_PCM/INT/LIT");
        let mut audio=Vec::new();element(&mut audio,0xB5,&48000f64.to_be_bytes());
        uint(&mut audio,0x9F,2);uint(&mut audio,0x6264,16);element(&mut track,0xE1,&audio);
    }
    let mut tracks=Vec::new();element(&mut tracks,0xAE,&track);element(&mut stream,0x1654AE6B,&tracks);
    Ok(stream)
}
fn packet_prefix(pts_ms:u64,bytes:usize)->Vec<u8>{
    let mut clock=Vec::new();uint(&mut clock,0xE7,pts_ms);
    let mut result=Vec::new();
    ebml_prefix(&mut result,0x1F43B675,clock.len()+1+8+4+bytes);
    result.extend(clock);ebml_prefix(&mut result,0xA3,4+bytes);
    result.extend_from_slice(&[0x81,0,0,0x80]);result
}
fn relative_pts(origin:u64,pts:u64,previous:Option<u64>)->Result<u64>{
    let ms=pts.checked_sub(origin).ok_or_else(||io::Error::other("packet predates video origin"))?/1_000_000;
    if origin==0||previous.is_some_and(|p|ms<=p){return Err(io::Error::other("packet timestamp did not advance"));}
    Ok(ms)
}
// Probe with the exact video settings we will use for authorized live recording.
fn video_encoding_args(encoder: VideoEncoder, quality: RecordingQuality) -> Vec<std::ffi::OsString> {
    // Snapshot rows already describe game presentation, not wl_output transform.
    let mut args: Vec<_> = [
        "-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2", "-c:v", encoder.name(), "-pix_fmt", "yuv420p",
        "-fps_mode", "vfr", "-enc_time_base", "1:1000", "-bf", "0",
    ].into_iter().map(std::ffi::OsString::from).collect();
    match encoder {
        VideoEncoder::X264 => args.extend(
            ["-preset", "ultrafast", "-tune", "zerolatency", "-crf", quality.crf()]
                .into_iter().map(std::ffi::OsString::from),
        ),
        _ => {
            args.push("-b:v".into());
            args.push(format!("{}k", quality.bitrate_kbps()).into());
        }
    }
    args
}

fn probe_encode_args(encoder: VideoEncoder, quality: RecordingQuality) -> Vec<std::ffi::OsString> {
    let mut args: Vec<_> = [
        "-hide_banner", "-v", "error", "-xerror", "-nostdin", "-n", "-copyts", "-f", "matroska",
        "-i", "pipe:0", "-frames:v", "3", "-an",
    ].into_iter().map(std::ffi::OsString::from).collect();
    args.extend(video_encoding_args(encoder, quality));
    args
}

fn ffmpeg_args(spec:Spec,encoder:VideoEncoder,quality:RecordingQuality,target:&Target,audio:bool)
    ->Result<Vec<std::ffi::OsString>>{
    spec.size()?;
    let mut args=Vec::new();
    {
        let mut add=|v:&[&str]|args.extend(v.iter().map(std::ffi::OsString::from));
        add(&["-hide_banner","-loglevel","error","-xerror","-nostdin","-n","-copyts",
            "-protocol_whitelist","pipe","-thread_queue_size","4","-analyzeduration","0",
            "-probesize","32","-f","matroska","-i","pipe:0"]);
        if audio {
            add(&["-protocol_whitelist","pipe","-thread_queue_size","8","-analyzeduration","0",
                "-probesize","32","-f","matroska","-i","pipe:3","-map","0:v:0","-map","1:a:0",
                "-c:a","aac","-b:a","160k"]);
        }else{add(&["-map","0:v:0","-an"]);}
    }
    args.extend(video_encoding_args(encoder, quality));
    let mut add=|v:&[&str]|args.extend(v.iter().map(std::ffi::OsString::from));
    let out=match target{
        Target::Manual(out)=>{add(&["-f","matroska"]);out},
        Target::Ring(out,_)=>{
            add(&["-force_key_frames",&format!("expr:gte(t,n_forced*{LIVE_SEGMENT_SECS})"),
                "-g",&(FPS*LIVE_SEGMENT_SECS).to_string(),"-f","segment","-segment_time",&LIVE_SEGMENT_SECS.to_string(),
                "-segment_start_number","0","-segment_list","pipe:1","-segment_list_type","csv","-segment_list_size","0",
                "-segment_format","mpegts","-reset_timestamps","1"]);out
        }
    };
    args.push(out.as_os_str().to_owned());Ok(args)
}

fn pcm_pipe()->Result<(OwnedFd,OwnedFd)>{
    let mut fd=[-1;2];
    // SAFETY: two writable ints; successful descriptors are owned immediately.
    if unsafe{libc::pipe2(fd.as_mut_ptr(),libc::O_CLOEXEC)}<0{return Err(io::Error::last_os_error());}
    Ok(unsafe{(OwnedFd::from_raw_fd(fd[0]),OwnedFd::from_raw_fd(fd[1]))})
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


struct Encoder { child:Child,finalized:Option<bool>,receipts:Option<JoinHandle<()>> }
impl Encoder {
    fn start(path:&Path,spec:Spec,e:VideoEncoder,quality:RecordingQuality,t:&Target,with_pcm:bool)
        ->Result<(Self,Option<File>)>{
        let mut cmd=media_command(path);
        cmd.args(ffmpeg_args(spec,e,quality,t,with_pcm)?).stdin(Stdio::piped())
            .stdout(if t.replay().is_some(){Stdio::piped()}else{Stdio::null()}).stderr(Stdio::null());
        let pcm=with_pcm.then(pcm_pipe).transpose()?;
        let mut pcm_out=None;
        if let Some((read,write))=pcm {
            let fd=read.as_raw_fd();
            set_nonblock(write.as_raw_fd())?;
            // SAFETY: child setup uses only fcntl/dup2; both original pipe ends
            // remain close-on-exec, and only descriptor 3 is inherited by FFmpeg.
            unsafe { cmd.pre_exec(move||{
                if fd==3 {
                    if libc::fcntl(fd,libc::F_SETFD,0)<0{return Err(io::Error::last_os_error());}
                }else if libc::dup2(fd,3)<0{return Err(io::Error::last_os_error());}
                Ok(())
            }); }
            // Keep the read FD alive in the parent until fork/spawn completes.
            pcm_out=Some((read,File::from(write)));
        }
        let mut child=cmd.spawn()?;
        let pcm_out=pcm_out.map(|(read,write)|{drop(read);write});
        if let Err(e)=child.stdin.as_ref().ok_or_else(||io::Error::other("missing video pipe"))
            .and_then(|s|set_nonblock(s.as_raw_fd())){
            super::terminate_and_reap(&mut child);return Err(e);
        }
        let receipts=if let Some(ledger)=t.replay(){
            let Some(stdout)=child.stdout.take() else{super::terminate_and_reap(&mut child);return Err(io::Error::other("missing segment close receipts"));};
            let ledger=ledger.clone();
            match thread::Builder::new().name("aurora-rec-segment-receipts".into()).spawn(move||read_segment_receipts(stdout,&ledger)){
                Ok(worker)=>Some(worker),Err(e)=>{super::terminate_and_reap(&mut child);return Err(e);}
            }
        } else {None};
        Ok((Self{child,finalized:None,receipts},pcm_out))
    }
    fn finish(&mut self)->bool{
        *self.finalized.get_or_insert_with(||{
            let ok=finish_child(&mut self.child,TIMEOUT);
            let receipts=self.receipts.take().is_none_or(|h|h.join().is_ok());ok&&receipts
        })
    }
}
impl Drop for Encoder{fn drop(&mut self){self.finish();}}

struct PcmFeed { stop:Arc<AtomicBool>, state:Arc<AtomicU8>, worker:Option<JoinHandle<()>> }
impl PcmFeed {
    fn start(mut source:GameAudio,mut pipe:File,grant:CaptureGrant,game:GameStream,epoch:u64,latest:Arc<AtomicU64>,origin:Arc<AtomicU64>)->Result<Self>{
        let stop=Arc::new(AtomicBool::new(false));let flag=stop.clone();
        let state=Arc::new(AtomicU8::new(0));let status=state.clone();
        let worker=thread::Builder::new().name("aurora-rec-game-pcm".into()).spawn(move||{
            let current=|source:&GameAudio|!flag.load(Ordering::Acquire)&&grant.valid()&&game.is_live()&&source.is_current(epoch);
            let mut previous=0;let mut previous_ms=None;let mut sent_header=false;
            let mut last_accepted=Instant::now();
            let mut partial=false;
            let result=(||->Result<()>{
                while current(&source){
                    if origin.load(Ordering::Acquire)!=0 && last_accepted.elapsed()>=TIMEOUT {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    let Some(packet)=source.next_pcm(Instant::now()+TICK)? else {continue;};
                    if !current(&source){return Err(cancelled());}
                    if packet.epoch!=epoch || packet.pts_ns<=previous || packet.pcm.is_empty()
                        || packet.pcm.len()>MAX_PCM_BYTES || packet.pcm.len()%4!=0 {
                        return Err(io::Error::other("invalid current-game PCM packet"));
                    }
                    if !now_monotonic_ns()?.checked_sub(packet.pts_ns).is_some_and(|age|age<=FRESH_NS){
                        return Err(io::Error::other("stale game PCM source"));
                    }
                    previous=packet.pts_ns;
                    let start=origin.load(Ordering::Acquire);
                    let video=latest.load(Ordering::Acquire);
                    if start==0 || packet.pts_ns<start {continue;}
                    if video==0 || packet.pts_ns.abs_diff(video)>FRESH_NS{return Err(io::Error::other("game audio/video phase diverged"));}
                    let ms=relative_pts(start,packet.pts_ns,previous_ms)?;
                    let prefix=packet_prefix(ms,packet.pcm.len());
                    let header=if sent_header{Vec::new()}else{packet_header(None)?};
                    let until=Instant::now()+Duration::from_nanos(FRESH_NS);
                    let mut accepted=false;
                    // All packet bytes are private already. Only finish this
                    // SAME admitted packet on a trusted ordinary menu cover.
                    for mut bytes in [header.as_slice(),prefix.as_slice(),packet.pcm.as_slice()] {
                        while !bytes.is_empty(){
                            if Instant::now()>=until{return Err(io::ErrorKind::TimedOut.into());}
                            let drain=accepted&&grant.ordinary_cover.load(Ordering::Acquire);
                            let result=if drain {pipe.write(bytes)} else {
                                grant.submit_if_current(||{
                                    if flag.load(Ordering::Acquire)||!game.is_live()||!source.is_current(epoch){return Err(cancelled());}
                                    pipe.write(bytes)
                                })
                            };
                            match result {
                                Ok(0)=>return Err(io::ErrorKind::WriteZero.into()),
                                Ok(n)=>{accepted=true;partial=true;bytes=&bytes[n..];},
                                Err(e) if e.kind()==io::ErrorKind::WouldBlock=>{poll(pipe.as_raw_fd(),libc::POLLOUT)?;},
                                Err(e) if e.kind()==io::ErrorKind::Interrupted && accepted &&
                                    grant.ordinary_cover.load(Ordering::Acquire)=>continue,
                                Err(e)=>return Err(e),
                            }
                        }
                    }
                    partial=false;sent_header=true;previous_ms=Some(ms);last_accepted=Instant::now();
                    status.store(1,Ordering::Release);
                }
                Ok(())
            })();
            if partial||(!flag.load(Ordering::Acquire)&&grant.valid()&&game.is_live()){status.store(2,Ordering::Release);}
            source.revoke();
            if let Err(e)=result && e.kind()!=io::ErrorKind::Interrupted {
                tracing::warn!(kind=?e.kind(),"scoped game PCM stopped");
            }
        })?;
        Ok(Self{stop,state,worker:Some(worker)})
    }
    fn ready(&self)->bool{self.state.load(Ordering::Acquire)==1}
    fn failed(&self)->bool{self.state.load(Ordering::Acquire)==2}
    fn finish(&mut self)->bool{
        self.stop.store(true,Ordering::Release);
        let joined=self.worker.take().is_none_or(|w|w.join().is_ok());
        joined&&!self.failed()
    }
}
impl Drop for PcmFeed{fn drop(&mut self){let _=self.finish();}}

fn frame_wait_expired(now:Instant,ready:bool,startup:Instant,last_frame:Instant)->bool{
    if ready {now.saturating_duration_since(last_frame)>=TIMEOUT} else {now>=startup}
}

fn record(stop:Arc<AtomicBool>,path:&Path,quality:RecordingQuality,target:Target,
    ready:&AtomicBool,grant:&CaptureGrant)->Result<()>{
    if !grant.valid(){return Err(cancelled());}
    let game=GameStream(Arc::new(Mutex::new(open_game_frames(&grant.scope)?)));
    let startup=Instant::now()+STARTUP;
    let mut order=FrameOrder::default();
    let mut codec=None;
    let mut encoder=None::<Encoder>;
    let mut admitted=None::<Spec>;
    let mut audio=None::<PcmFeed>;
    let latest=Arc::new(AtomicU64::new(0));
    let origin=Arc::new(AtomicU64::new(0));
    let mut prior_ms=None;
    let mut partial=false;
    let mut pixels=Vec::new();
    let mut frames=0u64;
    let mut last_frame=Instant::now();
    let result=(||{
        while !stop.load(Ordering::Acquire)&&grant.valid()&&game.is_live(){
            if target.replay().is_some_and(|l|!l.healthy()){return Err(io::Error::other("replay close receipt timeline invalid"));}
            if audio.as_ref().is_some_and(PcmFeed::failed){return Err(io::Error::other("game PCM stopped before authorization ended"));}
            // A stream of rejected/stale descriptors is not progress. Both
            // absolute deadlines apply even if next_frame never returns None.
            if frame_wait_expired(Instant::now(),ready.load(Ordering::Acquire),startup,last_frame){
                return Err(io::ErrorKind::TimedOut.into());
            }
            if grant.budget()==0{return Err(io::Error::other("recording quota exhausted"));}
            if let Target::Manual(p)=&target && std::fs::metadata(p).is_ok_and(|m|m.len()>=grant.budget()){break;}
            let tick=Instant::now();
            let frame=match game.next_frame(){
                Ok(Some(frame))=>frame,
                Ok(None)=>continue,
                Err(e) if !game.is_live()=>{let _=e;break;},
                Err(e)=>return Err(e),
            };
            if !order.accept(frame.epoch,frame.seq,frame.commit,frame.pts_ns){return Err(io::Error::other("game stream identity changed"));}
            let spec=Spec::of(&frame);let size=spec.size()?;
            if let Some(initial)=admitted && !initial.geometry(spec) {return Err(io::Error::other("approved game changed layout"));}
            match input_current(&game,grant,&stop,frame.pts_ns) {
                Ok(())=>{},
                Err(e) if e.kind()==io::ErrorKind::TimedOut=>continue,
                Err(e)=>return Err(e),
            }
            if codec.is_none(){
                // Roundtrip uses synthetic bytes at the authorized geometry.
                // Do NOT redeem audio on the metadata/probe frame: negotiation
                // can outlive that frame. First real video must independently
                // pass epoch/order, scope, freshness and layout again.
                drop(frame);
                admitted=Some(spec);
                let dir=target.directory().ok_or_else(||io::Error::other("invalid recording directory"))?;
                codec=Some(target_roundtrip(path,spec,dir,grant,&stop,startup,quality)?);
                continue;
            }
            if encoder.is_none(){
                let epoch=frame.epoch;
                input_current(&game,grant,&stop,frame.pts_ns)?;
                let receipt=if let Some(intent)=grant.audio_intent.as_ref(){
                    let intent=intent.lock().map_err(|_|cancelled())?.take().ok_or_else(cancelled)?;
                    let game=game.0.lock().map_err(|_|cancelled())?;
                    Some(game.confirm_game_audio(intent,&frame)?)
                }else{grant.audio.clone()};
                let audio_src=receipt.as_ref().map(|r|recording_audio::open(&grant.scope,epoch,r)).transpose()?;
                let checked=codec.as_ref().ok_or_else(cancelled)?;
                let (enc,pcm)=Encoder::start(path,spec,checked.encode,quality,&target,audio_src.is_some())?;
                if let Some(source)=audio_src {
                    let fd=pcm.ok_or_else(||io::Error::other("PCM transport unavailable"))?;
                    audio=Some(PcmFeed::start(source,fd,grant.clone(),game.clone(),epoch,latest.clone(),origin.clone())?);
                }
                encoder=Some(enc);
            }
            pixels.resize(size,0);
            match input_current(&game,grant,&stop,frame.pts_ns){
                Err(e) if e.kind()==io::ErrorKind::TimedOut=>continue,
                result=>result?,
            }
            frame.file().read_exact_at(&mut pixels,0)?; // exact immutable read-only snapshot supplied by 02
            match input_current(&game,grant,&stop,frame.pts_ns){
                Err(e) if e.kind()==io::ErrorKind::TimedOut=>continue,
                result=>result?,
            }
            let captured_at=Instant::now();
            let start=match origin.load(Ordering::Acquire){0=>frame.pts_ns,v=>v};
            let ms=relative_pts(start,frame.pts_ns,prior_ms)?;
            if prior_ms.is_some_and(|last|ms-last>FRESH_NS/1_000_000){return Err(io::Error::other("source video timeline interrupted"));}
            let header=if frames==0{packet_header(Some(spec))?}else{Vec::new()};
            let prefix=packet_prefix(ms,spec.row()?.checked_mul(spec.height as usize).ok_or(io::ErrorKind::InvalidData)?);
            // Let PCM establish its input stream while FFmpeg reads first video packet.
            origin.store(start,Ordering::Release);latest.store(frame.pts_ns,Ordering::Release);
            let out=encoder.as_mut().and_then(|e|e.child.stdin.as_mut())
                .ok_or_else(||io::Error::other("encoder video pipe closed"))?;
            let fd=out.as_raw_fd();
            // Single admission for this exact, already-copied packet. Safety
            // checks still run before every write in the normal live path.
            // The bounded cover drain is private; no subsequent GameFrame or
            // read of its fd can be obtained after the grant fence.
            let until=captured_at+Duration::from_nanos(FRESH_NS);
            let mut accepted=false;
            for mut bytes in [header.as_slice(),prefix.as_slice()].into_iter()
                .chain(pixels.chunks_exact(spec.stride as usize).map(|r|&r[..spec.width as usize*4])) {
                while !bytes.is_empty(){
                    if Instant::now()>=until{return Err(io::ErrorKind::TimedOut.into());}
                    let drain=accepted&&grant.ordinary_cover.load(Ordering::Acquire);
                    let wrote=if drain{out.write(bytes)}else{
                        input_current(&game,grant,&stop,frame.pts_ns).and_then(|()|
                            grant.submit_if_current(||{if !game.is_live(){return Err(cancelled());}out.write(bytes)}))
                    };
                    match wrote{
                        Ok(0)=>return Err(io::ErrorKind::WriteZero.into()),
                        Ok(n)=>{partial=true;accepted=true;bytes=&bytes[n..];},
                        Err(e) if e.kind()==io::ErrorKind::WouldBlock=>{poll(fd,libc::POLLOUT)?;},
                        Err(e) if e.kind()==io::ErrorKind::Interrupted && accepted &&
                            grant.ordinary_cover.load(Ordering::Acquire)=>continue,
                        Err(e)=>return Err(e),
                    }
                }
            }
            partial=false;
            input_current(&game,grant,&stop,frame.pts_ns)?;
            if let Some(ledger)=target.replay(){ledger.note_source_frame(captured_at,frame.pts_ns).map_err(io::Error::other)?;}
            prior_ms=Some(ms);
            drop(frame);
            frames=frames.saturating_add(1);last_frame=Instant::now();
            if encoder.as_mut().is_none_or(|e|!e.child.try_wait().is_ok_and(|s|s.is_none())) {return Err(io::Error::other("video encoder stopped"));}
            if audio.as_ref().is_none_or(PcmFeed::ready){ready.store(true,Ordering::Release);}
            if let Some(delay)=(tick+Duration::from_nanos(1_000_000_000/FPS as u64)).checked_duration_since(Instant::now()){
                thread::sleep(delay);
            }
        }
        Ok(())
    })();
    let expected=stop.load(Ordering::Acquire)||!grant.valid()||!game.is_live();
    game.cancel();
    let audio_ok=audio.as_mut().is_none_or(PcmFeed::finish);
    let flushed=encoder.as_mut().is_some_and(|encoder|{
        if partial||!audio_ok {super::terminate_and_reap(&mut encoder.child);false}else{encoder.finish()}
    });
    let end=capture_end(result,expected,ready.load(Ordering::Acquire),flushed&&audio_ok);
    if let Some(ledger)=target.replay(){if end.is_err(){ledger.fail("Replay capture ended unsuccessfully");}else{ledger.finish();}}
    if let Some(codec)=codec {
        tracing::debug!(codec=codec.encode.name(),hardware_decode=codec.hardware_decode,frames,finalized=flushed,
            "approved game recording ended; synthetic target roundtrip path");
    }
    end
}
fn capture_end(result:Result<()>,expected_stop:bool,first_frame:bool,flushed:bool)->Result<()>{
    if !(expected_stop&&result.as_ref().is_err_and(|e|e.kind()==io::ErrorKind::Interrupted)){result?;}
    if !first_frame||!flushed{return Err(io::Error::other("encoder did not finalize an approved recording"));}
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    fn spec(format:u32)->Spec{Spec{format,width:640,height:480,stride:640*4+8}}
    #[test]
    fn ui_w12_recording_privacy_format_and_explicit_audio_pipe(){
        let ring=Target::Ring("ring_%06d.ts".into(),Arc::new(ReplayLedger::new(PathBuf::new(),"ring_1_".into())));
        for (format,name) in [(AR24,"bgra"),(XR24,"bgr0")]{
            let layout=spec(format);
            assert_eq!(layout.pix_fmt().unwrap(),name);
            assert_eq!(layout.size().unwrap(),(640*4+8)*480);
            for audio in [false,true]{
                let args=ffmpeg_args(layout,VideoEncoder::X264,RecordingQuality::Medium,&ring,audio).unwrap();
                let v:Vec<_>=args.iter().map(|s|s.to_str().unwrap()).collect();
                assert!(v.windows(2).any(|p|p==["-f","matroska"]));
                assert!(v.contains(&"-copyts"));assert!(!v.contains(&"-use_wallclock_as_timestamps"));
                assert!(packet_header(Some(layout)).unwrap().windows(4).any(|b|b==b"BGRA"));
                assert!(v.windows(2).any(|p|p==["-segment_list","pipe:1"]));
                assert_eq!(v.contains(&"pipe:3"),audio);
                assert_eq!(v.contains(&"-an"),!audio);
                assert!(!v.contains(&"-segment_wrap"));
            }
        }
        assert!(spec(u32::from_le_bytes(*b"XB24")).size().is_err());
        assert!(Spec{stride:12,..spec(XR24)}.size().is_err());
        assert!(Spec{stride:u32::MAX,..spec(XR24)}.size().is_err());
    }
    #[test]
    fn ui_int14_codec_probe_uses_actual_capture_quality_options() {
        let target = Target::Manual("fixture.mkv".into());
        for encoder in [VideoEncoder::X264, VideoEncoder::V4l2, VideoEncoder::OpenH264, VideoEncoder::Mpeg4] {
            for (quality, rate, crf) in [
                (RecordingQuality::Low, "4000k", "28"),
                (RecordingQuality::Medium, "8000k", "23"),
                (RecordingQuality::High, "16000k", "18"),
            ] {
                let probe = probe_encode_args(encoder, quality);
                let live = ffmpeg_args(spec(XR24), encoder, quality, &target, false).unwrap();
                let start = probe.iter().position(|arg| arg.to_str() == Some("-vf")).unwrap();
                let video = &probe[start..];
                assert!(live.windows(video.len()).any(|options| options == video));
                let (key, value) = if encoder == VideoEncoder::X264 { ("-crf", crf) } else { ("-b:v", rate) };
                assert_eq!(video[video.len()-2].to_str(), Some(key));
                assert_eq!(video.last().unwrap().to_str(), Some(value));
            }
        }
    }

    #[test]
    fn ui_w13_source_pts_packets_have_common_origin_and_reject_replay(){
        let start=9_000_000_000;
        assert_eq!(relative_pts(start,start,None).unwrap(),0);
        assert_eq!(relative_pts(start,start+37_000_000,Some(0)).unwrap(),37);
        assert_eq!(relative_pts(start,start+112_000_000,Some(37)).unwrap(),112);
        assert!(relative_pts(start,start-1,None).is_err());
        assert!(relative_pts(start,start+37_999_999,Some(37)).is_err());
        assert_ne!(packet_prefix(37,16),packet_prefix(112,16));
        assert!(packet_header(None).unwrap().windows(13).any(|b|b==b"A_PCM/INT/LIT"));
    }
    #[test]
    fn ui_w15_stale_frames_or_silence_cannot_renew_source_deadlines(){
        let t=Instant::now();
        assert!(!frame_wait_expired(t+Duration::from_millis(20),true,t+STARTUP,t));
        assert!(frame_wait_expired(t+TIMEOUT,true,t+STARTUP,t));
        assert!(frame_wait_expired(t+STARTUP,false,t+STARTUP,t));
    }
    #[test]
    fn ui_w12_recording_rejects_foreign_epoch_replay_and_out_of_order_timestamp(){
        let mut order=FrameOrder::default();
        assert!(!order.accept(0,1,1,1));
        assert!(order.accept(7,1,11,21));
        assert!(!order.accept(8,2,12,22));
        assert!(!order.accept(7,1,13,23));
        assert!(!order.accept(7,2,11,24));
        assert!(!order.accept(7,2,12,21));
        assert!(order.accept(7,2,12,22));
    }
    #[test]
    fn ui_w12_recording_revocation_requires_a_frame_and_verified_mux(){
        assert!(capture_end(Err(cancelled()),true,true,true).is_ok());
        assert!(capture_end(Err(cancelled()),true,false,true).is_err());
        assert!(capture_end(Err(cancelled()),true,true,false).is_err());
        assert!(capture_end(Err(cancelled()),false,true,true).is_err());
        assert!(capture_end(Err(io::ErrorKind::PermissionDenied.into()),true,true,true).is_err());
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

    #[test]
    fn w15_native_probe_write_frame_retries_nonblocking_without_truncating_payload() {
        let stop = AtomicBool::new(false);
        let mut bytes = Vec::new();
        let mut attempts = 0;
        let mut waits = 0;
        write_frame(&[1, 2, 99, 3, 4, 99], 3, 2, &stop, |src| {
            attempts += 1;
            if attempts == 1 { return Err(io::ErrorKind::WouldBlock.into()); }
            bytes.push(src[0]);
            Ok(1)
        }, || { waits += 1; Ok(()) }).unwrap();
        assert_eq!(bytes, [1, 2, 3, 4]);
        assert_eq!(waits, 1);
        assert_eq!(write_frame(&[], 2, 2, &stop, |_| panic!("invalid frame wrote bytes"),
            || panic!("invalid frame waited")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(write_frame(&[1, 2], 2, 2, &stop, |_| Ok(0),
            || panic!("zero write waited")).unwrap_err().kind(), io::ErrorKind::WriteZero);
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
