//! Short official startup movies. Never treats a suffix as container/codec proof.
//! The remote source is separate from local recordings and the MP4/HLS engine.
#[cfg(target_os = "linux")]
use super::Audio;
use super::Shared;
use std::{sync::Arc, time::Duration};

const BYTES: usize = 32 * 1024 * 1024;
const SECONDS: f64 = 60.0;
const PIXELS: u64 = 1920 * 1080;
const MAX_BLOCKS: usize = 16_384;
const BAD: &str = "Malformed or truncated WebM";
const LIMIT: &str = "WebM exceeds the startup movie limits";
const FORMAT: &str = "Requires a WebM VP8/VP9 picture and optional Opus/Vorbis sound";
type R<T> = Result<T, &'static str>;

pub(super) fn source_url(raw: &str) -> R<reqwest::Url> {
    super::steam_startup_source_url(raw, super::SteamStartupMedia::Webm)
}
#[cfg(test)]
fn same_item(raw: &str, expected: &str) -> bool {
    super::steam_startup_same_item(raw, expected, super::SteamStartupMedia::Webm)
}

#[derive(Clone, Copy, Debug)]
struct Meta {
    width: usize,
    height: usize,
    duration: f64,
    audio: bool,
}
#[derive(Default)]
struct Track {
    id: Option<u64>,
    kind: Option<u64>,
    codec: Option<Vec<u8>>,
    width: Option<u64>,
    height: Option<u64>,
    step: Option<u64>,
    channels: Option<u64>,
}
fn once<T>(slot: &mut Option<T>, v: T) -> R<()> {
    if slot.replace(v).is_some() {
        Err(BAD)
    } else {
        Ok(())
    }
}
fn uint(b: &[u8]) -> R<u64> {
    if b.is_empty() || b.len() > 8 {
        return Err(BAD);
    }
    Ok(b.iter().fold(0u64, |v, &x| (v << 8) | u64::from(x)))
}
fn float(b: &[u8]) -> R<f64> {
    match b.len() {
        4 => Ok(f32::from_be_bytes(b.try_into().map_err(|_| BAD)?) as f64),
        8 => Ok(f64::from_be_bytes(b.try_into().map_err(|_| BAD)?)),
        _ => Err(BAD),
    }
}
fn vint(input: &mut &[u8], id: bool) -> R<(u64, bool)> {
    let head = *input.first().ok_or(BAD)?;
    let n = head.leading_zeros() as usize + 1;
    if n > if id { 4 } else { 8 } {
        return Err(BAD);
    }
    let bytes = input.get(..n).ok_or(BAD)?;
    let mut v = if id {
        u64::from(head)
    } else {
        u64::from(head) & (0xffu64 >> n)
    };
    for &b in &bytes[1..] {
        v = (v << 8) | u64::from(b)
    }
    *input = &input[n..];
    Ok((v, !id && v == ((1u64 << (7 * n)) - 1)))
}
fn element<'a>(input: &mut &'a [u8], budget: &mut usize) -> R<(u64, &'a [u8])> {
    *budget = budget.checked_sub(1).ok_or(LIMIT)?;
    let (id, _) = vint(input, true)?;
    let (n, open) = vint(input, false)?;
    let n = if open && id == 0x18538067 {
        input.len()
    } else if open {
        return Err(BAD);
    } else {
        usize::try_from(n).map_err(|_| LIMIT)?
    };
    let remaining: &'a [u8] = *input;
    let body = remaining.get(..n).ok_or(BAD)?;
    *input = &remaining[n..];
    Ok((id, body))
}
fn track(mut data: &[u8], budget: &mut usize) -> R<Track> {
    let mut t = Track::default();
    while !data.is_empty() {
        let (id, mut b) = element(&mut data, budget)?;
        match id {
            0xd7 => once(&mut t.id, uint(b)?)?,
            0x83 => once(&mut t.kind, uint(b)?)?,
            0x86 => {
                if b.len() > 32 {
                    return Err(FORMAT);
                }
                once(&mut t.codec, b.to_vec())?
            }
            0x23e383 => once(&mut t.step, uint(b)?)?,
            0xe0 => {
                while !b.is_empty() {
                    let (i, v) = element(&mut b, budget)?;
                    match i {
                        0xb0 => once(&mut t.width, uint(v)?)?,
                        0xba => once(&mut t.height, uint(v)?)?,
                        0x53c0 if uint(v)? != 0 => return Err(FORMAT),
                        _ => {}
                    }
                }
            }
            0xe1 => {
                while !b.is_empty() {
                    let (i, v) = element(&mut b, budget)?;
                    if i == 0x9f {
                        once(&mut t.channels, uint(v)?)?
                    }
                }
            }
            0x6d80 | 0xe2 | 0x6624 | 0x7446 => return Err(FORMAT), // encodings, track operations/transforms
            0x23314f if float(b)? != 1.0 => return Err(FORMAT),
            0x537f if uint(b)? != 0 => return Err(FORMAT),
            0xb9 if uint(b)? == 0 => return Err(FORMAT),
            0x63a2 if b.len() > 65536 => return Err(LIMIT),
            _ => {}
        }
    }
    if t.id.is_none_or(|n| n == 0 || n > 126) {
        return Err(FORMAT);
    }
    Ok(t)
}
fn inspect(data: &[u8], live: impl Fn() -> bool) -> R<Meta> {
    if data.is_empty() || data.len() > BYTES {
        return Err(LIMIT);
    }
    let mut budget = 120_000usize;
    let mut root = data;
    let (id, mut header) = element(&mut root, &mut budget)?;
    if id != 0x1a45dfa3 {
        return Err(BAD);
    }
    let mut doc = None;
    while !header.is_empty() {
        let (id, b) = element(&mut header, &mut budget)?;
        match id {
            0x4282 => once(&mut doc, b)?,
            0x42f7 if uint(b)? != 1 => return Err(FORMAT),
            0x4285 if uint(b)? > 4 => return Err(FORMAT),
            _ => {}
        }
    }
    if doc != Some(&b"webm"[..]) {
        return Err(FORMAT);
    }
    let (id, mut seg) = element(&mut root, &mut budget)?;
    if id != 0x18538067 || !root.is_empty() {
        return Err(BAD);
    }
    let (mut info, mut tracks) = (false, false);
    let (mut scale, mut declared) = (None, None);
    let (mut video, mut audio) = (None::<Track>, None::<Track>);
    let (mut nblock, mut nvideo, mut end) = (0usize, 0usize, 0.0f64);
    while !seg.is_empty() {
        if !live() {
            return Err("WebM cancelled");
        }
        let (id, mut b) = element(&mut seg, &mut budget)?;
        match id {
            0x1549a966 => {
                if info || nblock > 0 {
                    return Err(BAD);
                }
                info = true;
                while !b.is_empty() {
                    let (i, v) = element(&mut b, &mut budget)?;
                    match i {
                        0x2ad7b1 => once(&mut scale, uint(v)?)?,
                        0x4489 => once(&mut declared, float(v)?)?,
                        0x3cb923 | 0x3eb923 | 0x4444 => return Err(FORMAT),
                        _ => {}
                    }
                }
            }
            0x1654ae6b => {
                if tracks || nblock > 0 {
                    return Err(BAD);
                }
                tracks = true;
                while !b.is_empty() {
                    let (i, v) = element(&mut b, &mut budget)?;
                    if i != 0xae {
                        continue;
                    }
                    let t = track(v, &mut budget)?;
                    match (t.kind, t.codec.as_deref()) {
                        (Some(1), Some(b"V_VP8" | b"V_VP9")) => once(&mut video, t)?,
                        (Some(2), Some(b"A_OPUS" | b"A_VORBIS"))
                            if (1..=2).contains(&t.channels.unwrap_or(1)) =>
                        {
                            once(&mut audio, t)?
                        }
                        _ => return Err(FORMAT),
                    }
                }
            }
            0x1f43b675 => {
                let v = video.as_ref().ok_or(FORMAT)?;
                if !info || audio.as_ref().is_some_and(|a| a.id == v.id) {
                    return Err(BAD);
                }
                let ns = scale.unwrap_or(1_000_000);
                if !(1_000..=1_000_000_000).contains(&ns) {
                    return Err(LIMIT);
                }
                let mut base = None;
                while !b.is_empty() {
                    if !live() {
                        return Err("WebM cancelled");
                    }
                    let (i, mut block) = element(&mut b, &mut budget)?;
                    let mut block_dur = None;
                    if i == 0xe7 {
                        once(&mut base, uint(block)?)?;
                        continue;
                    }
                    if i == 0xa0 {
                        let mut found = None;
                        while !block.is_empty() {
                            let (i, v) = element(&mut block, &mut budget)?;
                            match i {
                                0xa1 => once(&mut found, v)?,
                                0x9b => once(&mut block_dur, uint(v)?)?,
                                0xa4 | 0x75a1 => return Err(FORMAT),
                                _ => {}
                            }
                        }
                        block = found.ok_or(BAD)?;
                    } else if i != 0xa3 {
                        continue;
                    }
                    nblock += 1;
                    if nblock > MAX_BLOCKS || block.len() > 4 * 1024 * 1024 {
                        return Err(LIMIT);
                    }
                    let (tid, unknown) = vint(&mut block, false)?;
                    if unknown || block.len() < 4 {
                        return Err(BAD);
                    }
                    let st = if Some(tid) == v.id {
                        nvideo += 1;
                        if block[2] & 6 != 0 {
                            return Err(FORMAT);
                        }
                        v
                    } else {
                        audio.as_ref().filter(|a| a.id == Some(tid)).ok_or(FORMAT)?
                    };
                    let tick = i128::from(base.ok_or(BAD)?)
                        + i128::from(i16::from_be_bytes([block[0], block[1]]));
                    let pts = (tick as f64) * (ns as f64) * 1e-9;
                    if !(-0.25..=SECONDS).contains(&pts) {
                        return Err(LIMIT);
                    }
                    let step = block_dur
                        .map(|x| x as f64 * ns as f64 * 1e-9)
                        .or_else(|| st.step.map(|x| x as f64 * 1e-9))
                        .unwrap_or(if st.kind == Some(1) { 1.0 / 30.0 } else { 0.02 });
                    if !(0.0..=SECONDS).contains(&step) || pts + step > SECONDS + 0.000001 {
                        return Err(LIMIT);
                    }
                    end = end.max(pts + step);
                }
            }
            0x114d9b74 | 0x1c53bb6b | 0x1254c367 | 0xec | 0xbf => {} // seek table, cues, tags, padding, CRC
            _ => return Err(FORMAT),
        }
    }
    let t = video.ok_or(FORMAT)?;
    let w = t.width.ok_or(BAD)?;
    let h = t.height.ok_or(BAD)?;
    if nvideo == 0 || w == 0 || h == 0 || w > 1920 || h > 1920 || w * h > PIXELS {
        return Err(LIMIT);
    }
    if let Some(d) = declared {
        let secs = d * scale.unwrap_or(1_000_000) as f64 * 1e-9;
        if !secs.is_finite() || secs <= 0.0 || secs > SECONDS + 0.000001 {
            return Err(LIMIT);
        }
        end = end.max(secs);
    }
    if end <= 0.0 || end > SECONDS + 0.000001 {
        return Err(BAD);
    }
    Ok(Meta {
        width: w as usize,
        height: h as usize,
        duration: end,
        audio: audio.is_some(),
    })
}
pub(super) async fn start(sh: Arc<Shared>, raw: String) {
    if let Err(e) = load(sh.clone(), raw).await {
        if !sh.stopped() {
            sh.fail(e)
        }
    }
}
async fn load(sh: Arc<Shared>, raw: String) -> R<()> {
    let (url, anchor) = super::SteamStartupAnchor::parse(&raw, super::SteamStartupMedia::Webm)?;
    if !cfg!(target_os = "linux") {
        return Err("WebM playback requires the native Linux FFmpeg backend");
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .dns_resolver(Arc::new(super::TrustedSteamCdnDnsResolver))
        .redirect(anchor.redirect_policy())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(35))
        .build()
        .map_err(|_| "WebM HTTPS client unavailable")?;
    let mut res = client
        .get(url)
        .send()
        .await
        .map_err(|_| "WebM HTTPS request failed")?;
    anchor.verify_final_response(res.status(), res.url(), res.remote_addr())?;
    let length = res.content_length();
    if length.is_some_and(|n| n == 0 || n > BYTES as u64) {
        return Err(LIMIT);
    }
    let mut buf = Vec::new();
    buf.try_reserve_exact(length.unwrap_or(BYTES as u64) as usize)
        .map_err(|_| LIMIT)?;
    while let Some(c) = res.chunk().await.map_err(|_| "WebM download interrupted")? {
        if sh.stopped() {
            return Ok(());
        }
        if buf
            .len()
            .checked_add(c.len())
            .is_none_or(|n| n > BYTES || length.is_some_and(|s| n as u64 > s))
        {
            return Err(LIMIT);
        }
        buf.extend_from_slice(&c);
    }
    if length.is_some_and(|n| n != buf.len() as u64) {
        return Err(BAD);
    }
    #[cfg(target_os = "linux")]
    {
        std::thread::Builder::new()
            .name("steam-webm".into())
            .spawn(move || {
                let result = inspect(&buf, || !sh.stopped())
                    .and_then(|meta| native::play(&sh, Arc::new(buf), meta));
                if let Err(e) = result {
                    if !sh.stopped() {
                        sh.fail(e)
                    }
                }
            })
            .map_err(|_| "Could not start WebM decoder")?;
    }
    Ok(())
}

// FFmpeg is used only as a codec/demuxer: fixed binary, fixed pipe endpoints,
// no shell/URL passed to it, no paths supplied by the asset and no player.
// One bounded stdout record in flight, one on the reader and one at the
// consumer. Scope owns both pipe threads and always kills/reaps the child.
#[cfg(any(target_os = "linux", test))]
mod codec {
    use super::{LIMIT, Meta, R, SECONDS};
    use std::{
        io::{Read, Write},
        process::{Child, Command, Stdio},
        sync::{Arc, mpsc},
        time::{Duration, Instant},
    };
    const FAIL: &str = "FFmpeg could not decode this WebM track";
    pub(super) const FPS: usize = 30;
    pub(super) const RATE: usize = 48_000;
    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    pub(super) fn decode(
        bin: &std::ffi::OsStr,
        bytes: Arc<Vec<u8>>,
        m: Meta,
        t: f64,
        audio: bool,
        live: impl Fn() -> bool,
        mut put: impl FnMut(&[u8]) -> R<()>,
    ) -> R<()> {
        if !live() {
            return Ok(());
        }
        let mut c = Command::new(bin);
        c.env_remove("FFREPORT").args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-xerror",
            "-max_alloc",
            "67108864",
            "-protocol_whitelist",
            "pipe",
            "-format_whitelist",
            "matroska,webm",
            "-codec_whitelist",
            "vp8,vp9,opus,vorbis",
            "-max_streams",
            "2",
            "-threads",
            "1",
            "-max_pixels",
            "2073600",
            "-err_detect",
            "explode",
            "-f",
            "matroska",
            "-i",
            "pipe:0",
            "-ss",
            &format!("{t:.6}"),
            "-filter_threads",
            "1",
            "-threads",
            "1",
        ]);
        let size = if audio {
            c.args([
                "-map",
                "0:a:0",
                "-vn",
                "-sn",
                "-dn",
                "-af",
                "aresample=48000:async=1:first_pts=0",
                "-ac",
                "2",
                "-ar",
                "48000",
                "-c:a",
                "pcm_f32le",
                "-f",
                "f32le",
            ]);
            960 * 2 * 4
        } else {
            c.args([
                "-map",
                "0:v:0",
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &format!(
                    "fps={FPS}:start_time=0:eof_action=pass,scale={}:{}",
                    m.width, m.height
                ),
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
            ]);
            m.width * m.height * 4
        };
        let mut proc = ChildGuard(
            c.arg("pipe:1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| "Native FFmpeg WebM decoder unavailable")?,
        );
        let mut stdin = proc.0.stdin.take().ok_or(FAIL)?;
        let mut stdout = proc.0.stdout.take().ok_or(FAIL)?;
        std::thread::scope(|scope| -> R<()> {
            let write = std::thread::Builder::new()
                .name("webm-input".into())
                .spawn_scoped(scope, move || stdin.write_all(&bytes))
                .map_err(|_| FAIL)?;
            let (tx, rx) = mpsc::sync_channel(1);
            let read = std::thread::Builder::new()
                .name("webm-output".into())
                .spawn_scoped(scope, move || -> std::io::Result<()> {
                    loop {
                        let mut chunk = vec![0; size];
                        let mut n = 0;
                        while n < size {
                            match stdout.read(&mut chunk[n..]) {
                                Ok(0) => break,
                                Ok(k) => n += k,
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                                Err(e) => return Err(e),
                            }
                        }
                        if n != 0 {
                            chunk.truncate(n);
                            if tx.send(chunk).is_err() {
                                break;
                            }
                        }
                        if n < size {
                            break;
                        }
                    }
                    Ok(())
                });
            // Move the guard inside the scope: failure to spawn a pipe reader,
            // cancellation or an early return cannot strand a joined writer.
            let mut child = proc;
            let read = read.map_err(|_| FAIL)?;
            let progress = (|| -> R<()> {
                let mut count = 0usize;
                let mut idle = Instant::now();
                loop {
                    if !live() {
                        return Ok(());
                    }
                    match rx.recv_timeout(Duration::from_millis(35)) {
                        Ok(v) => {
                            if (!audio && v.len() != size) || (audio && v.len() % 8 != 0) {
                                return Err(FAIL);
                            }
                            count = count
                                .checked_add(if audio { v.len() / 8 } else { 1 })
                                .ok_or(LIMIT)?;
                            let max = if audio { RATE } else { FPS };
                            if count > (SECONDS as usize + 1) * max {
                                return Err(LIMIT);
                            }
                            put(&v)?;
                            idle = Instant::now();
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if idle.elapsed() > Duration::from_secs(12) {
                                return Err("WebM decoder timed out");
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                loop {
                    if !live() {
                        return Ok(());
                    }
                    match child.0.try_wait().map_err(|_| FAIL)? {
                        Some(s) if s.success() => break,
                        Some(_) => return Err(FAIL),
                        None if idle.elapsed() > Duration::from_secs(12) => {
                            return Err("WebM decoder did not finish");
                        }
                        None => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
                if count == 0 && t == 0.0 {
                    return Err("WebM contains no decodable frames");
                }
                Ok(())
            })();
            // Close receiver before joining reader; kill first to unblock both pipes.
            drop(rx);
            drop(child);
            let written = write.join();
            let read = read.join();
            progress?;
            if live() && (!matches!(written, Ok(Ok(()))) || !matches!(read, Ok(Ok(())))) {
                return Err(FAIL);
            }
            Ok(())
        })
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::{Audio, Meta, R, Shared, codec};
    use crate::{Frame, MAX_FRAMES, UNSEEN, pulse::Output};
    use std::{ffi::OsStr, sync::Arc, time::Instant};
    const BIN: &str = "/usr/bin/ffmpeg";
    /// No audio track is manufactured, or dropped as a "supported" combo.
    pub(super) fn play(sh: &Arc<Shared>, bytes: Arc<Vec<u8>>, m: Meta) -> R<()> {
        if sh.stopped() {
            return Ok(());
        }
        if m.audio {
            let s = sh.clone();
            let b = bytes.clone();
            std::thread::Builder::new()
                .name("webm-audio".into())
                .spawn(move || {
                    if let Err(e) = sound(&s, b, m) {
                        if !s.stopped() {
                            s.fail(e)
                        }
                    }
                })
                .map_err(|_| "Could not start WebM audio")?;
        }
        {
            let mut st = sh.lock();
            if sh.stopped() {
                return Ok(());
            }
            st.ready = true;
            st.duration = m.duration;
            if !m.audio {
                st.audio = Audio::Off;
                st.audio_eos = true;
            }
        }
        sh.notify();
        sh.repaint();
        while !sh.stopped() {
            let (epoch, target) = {
                let st = sh.lock();
                (st.epoch, st.target)
            };
            let live = || !sh.stopped() && sh.epoch() == epoch;
            let mut index = 0usize;
            let result = codec::decode(
                OsStr::new(BIN),
                bytes.clone(),
                m,
                target,
                false,
                live,
                |data| {
                    let pts = target + index as f64 / codec::FPS as f64;
                    index += 1;
                    let mut st = sh.lock();
                    while live() && st.frames.len() >= MAX_FRAMES {
                        st = sh.wait(st, 50);
                    }
                    if !live() {
                        return Ok(());
                    }
                    let first = st.frames.is_empty();
                    let image = egui::ColorImage::from_rgba_unmultiplied([m.width, m.height], data);
                    st.frames.push_back(Frame { pts, image });
                    st.has_frame = true;
                    drop(st);
                    sh.notify();
                    if first {
                        sh.repaint()
                    }
                    Ok(())
                },
            );
            if !live() {
                continue;
            }
            result?;
            let mut st = sh.lock();
            if st.epoch != epoch {
                continue;
            }
            st.video_eos = true;
            sh.notify();
            sh.repaint();
            while st.epoch == epoch && !sh.stopped() {
                st = sh.wait(st, 125);
            }
        }
        Ok(())
    }
    fn sound(sh: &Arc<Shared>, bytes: Arc<Vec<u8>>, m: Meta) -> R<()> {
        // Bounded stereo decode (at most 61 s x 48 kHz); owned in RAM, reused
        // on seek. Never fall back to silent playback for an undecodable track.
        let mut pcm = Vec::<f32>::new();
        let max = (super::SECONDS as usize + 1) * codec::RATE * 2;
        pcm.try_reserve_exact(max).map_err(|_| super::LIMIT)?;
        codec::decode(
            OsStr::new(BIN),
            bytes,
            m,
            0.0,
            true,
            || !sh.stopped(),
            |raw| {
                if pcm.len().checked_add(raw.len() / 4).is_none_or(|n| n > max) {
                    return Err(super::LIMIT);
                }
                for s in raw.chunks_exact(4) {
                    let x = f32::from_le_bytes(s.try_into().map_err(|_| super::BAD)?);
                    if !x.is_finite() {
                        return Err(super::BAD);
                    }
                    pcm.push(x);
                }
                Ok(())
            },
        )?;
        if sh.stopped() {
            return Ok(());
        }
        const FAILURE: &str = "WebM audio output unavailable";
        struct FlushOnDrop(Output);
        impl Drop for FlushOnDrop {
            fn drop(&mut self) {
                let _ = self.0.reset();
            }
        }
        let mut sink = FlushOnDrop(Output::new(codec::RATE as u32, 2).map_err(|_| FAILURE)?);
        let out = &mut sink.0;
        let mut epoch = u64::MAX;
        let mut at = 0usize;
        let mut base = 0.0;
        let mut running = false;
        let mut volume = -1.0;
        while !sh.stopped() {
            let (g, target, want, vol, ready) = {
                let st = sh.lock();
                (
                    st.epoch,
                    st.target,
                    !st.paused && !st.auto_paused && st.last_poll.elapsed() <= UNSEEN,
                    if st.muted { 0.0 } else { st.volume * st.volume },
                    st.has_frame || st.video_eos,
                )
            };
            if g != epoch {
                out.reset().map_err(|_| FAILURE)?;
                epoch = g;
                base = target;
                at = ((base * codec::RATE as f64).round() as usize)
                    .saturating_mul(2)
                    .min(pcm.len());
                running = false;
                let mut st = sh.lock();
                if st.epoch == epoch {
                    st.audio = Audio::On;
                    st.audio_eos = false;
                }
                drop(st);
                sh.notify();
            }
            if volume != vol {
                out.set_volume(vol).map_err(|_| FAILURE)?;
                volume = vol;
            }
            if want && ready {
                let n = (out.free().map_err(|_| FAILURE)? as usize * 2)
                    .min(1920)
                    .min(pcm.len() - at);
                if sh.stopped() || sh.epoch() != epoch {
                    continue;
                }
                if n > 0 {
                    out.write(&pcm[at..at + n]).map_err(|_| FAILURE)?;
                    at += n;
                }
                if !running {
                    out.start().map_err(|_| FAILURE)?;
                    running = true;
                }
            } else if running {
                out.stop().map_err(|_| FAILURE)?;
                running = false;
            }
            let played = base + out.played().map_err(|_| FAILURE)?;
            let done = at == pcm.len() && out.queued().map_err(|_| FAILURE)? == 0;
            let mut st = sh.lock();
            if st.epoch != epoch {
                continue;
            }
            st.clock = played;
            st.clock_at = Instant::now();
            st.running = running;
            st.audio_eos = done;
            if done {
                // permit wall-clock progress through any silent video tail
                st.audio = Audio::Off;
                st.running = false;
                sh.notify();
                sh.repaint();
                while st.epoch == epoch && !sh.stopped() {
                    st = sh.wait(st, 100);
                }
            } else {
                drop(sh.wait(st, 10));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Generated from three solid black 16x16 frames at 10 Hz; no audio, files,
    // network, account, or proprietary input. Only elementary video is VP8.
    const CLIP: &str = "1a45dfa39f4286810142f7810142f2810442f381084282847765626d42878102428581021853806701ffffffffffffff114d9b74ab4dbb8b53ab841549a96653ac81a14dbb8b53ab841654ae6b53ac81cb4dbb8c53ab841254c36753ac820118ec010000000000006800000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001549a966a52ad7b1830f42404d808c4c61766636312e372e31303057418c4c61766636312e372e3130301654ae6bc8ae010000000000003fd7810173c5886640452afda1942f9c810022b59c83756e648881008685565f56503883810123e3838405f5e100e090b08110ba81109a810255b08455b981011254c367d773739f63c08067c89945a387454e434f44455244878c4c61766636312e372e3130307373b263c08b63c5886640452afda1942f67c8a145a387454e434f4445524487944c61766336312e31392e313031206c69627670781f43b675f2e78100a3a3810000801002009d012a100010000047088585888584880202000c0d6000feffab5080a3a3810064801002009d012a100010000047088585888584880202000c0d6000feffab5080a3a38100c8801002009d012a100010000047088585888584880202000c0d6000feffab5080";
    fn clip() -> Vec<u8> {
        CLIP.as_bytes()
            .chunks_exact(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect()
    }
    #[test]
    fn w49_webm_trusted_asset_and_redirect_policy() {
        let u = "https://shared.fastly.steamstatic.com/community_assets/images/items/7/black.webm";
        assert!(crate::Source::steam_webm(u).is_ok());
        assert!(same_item(
            &u.replace("shared.fastly", "shared.akamai"),
            "7/black.webm"
        ));
        assert!(!same_item(&u.replace("/7/", "/8/"), "7/black.webm"));
        assert!(!same_item(
            &u.replace("black.webm", "other.webm"),
            "7/black.webm"
        ));
        assert!(source_url(&format!("{u}?key=1")).is_err());
        for bad in [
            u.replace("https:", "http:"),
            u.replace(".com/", ".com:8443/"),
            u.replace(".com/", ".com.example/"),
            u.replace("https://", "https://a:b@"),
            u.replace("https://", "https://@"),
            u.replace("/7/", "/0/"),
            u.replace("/7/", "/6/../7/"),
            u.replace("/7/", "/7/%2e%2e/7/"),
            u.replace("/7/", "/7/%2F"),
            u.replace(".webm", ".mp4"),
            format!("{u}#clip"),
            "file:///x.webm".into(),
        ] {
            assert!(source_url(&bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn w53_webm_shared_anchor_enforces_bounded_alias_redirects_and_final_receipt() {
        let u = "https://shared.fastly.steamstatic.com/community_assets/images/items/7/black.webm";
        let (_parsed, anchor) =
            super::super::SteamStartupAnchor::parse(u, super::super::SteamStartupMedia::Webm)
                .unwrap();
        let alias = reqwest::Url::parse(
            "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/7/black.webm",
        )
        .unwrap();
        assert!(anchor.allow_redirect(1, &alias));
        assert!(anchor.allow_redirect(2, &alias));
        assert!(!anchor.allow_redirect(3, &alias));
        for blocked in [
            u.replace("/7/", "/8/"),
            u.replace("black.webm", "other.webm"),
            u.replace(".webm", ".mp4"),
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/7/black.webm".into(),
            format!("{u}?key=1"),
        ] {
            let target = reqwest::Url::parse(&blocked).unwrap();
            assert!(!anchor.allow_redirect(1, &target), "{blocked}");
        }
        let ok_ip: std::net::SocketAddr = "1.1.1.1:443".parse().unwrap();
        let bad_ip: std::net::SocketAddr = "127.0.0.1:443".parse().unwrap();
        let mismatched = reqwest::Url::parse(&u.replace("black.webm", "other.webm")).unwrap();
        assert!(anchor.verify_final_response(reqwest::StatusCode::OK, &alias, Some(ok_ip)).is_ok());
        assert!(anchor.verify_final_response(reqwest::StatusCode::OK, &mismatched, Some(ok_ip)).is_err());
        assert!(anchor.verify_final_response(reqwest::StatusCode::PARTIAL_CONTENT, &alias, Some(ok_ip)).is_err());
        assert!(anchor.verify_final_response(reqwest::StatusCode::OK, &alias, None).is_err());
        assert!(anchor.verify_final_response(reqwest::StatusCode::OK, &alias, Some(bad_ip)).is_err());
    }
    #[test]
    fn w49_webm_real_silent_vp8_metadata_not_mp4_or_matroska() {
        let data = clip();
        let m = inspect(&data, || true).unwrap();
        assert_eq!((m.width, m.height, m.audio), (16, 16, false));
        assert!((m.duration - 0.3).abs() < 0.000001);
        assert!(inspect(&data, || false).is_err());
        assert!(inspect(b"\0\0\0\x18ftypisom", || true).is_err());
        let mut bad = data.clone();
        let at = bad.windows(4).position(|p| p == b"webm").unwrap();
        bad[at..at + 4].copy_from_slice(b"xxxx");
        assert!(inspect(&bad, || true).is_err());
        let mut codec = data.clone();
        let at = codec.windows(5).position(|p| p == b"V_VP8").unwrap();
        codec[at..at + 5].copy_from_slice(b"V_BAD");
        assert!(inspect(&codec, || true).is_err());
        let mut dimensions = data.clone();
        let at = dimensions
            .windows(6)
            .position(|p| p == [0xb0, 0x81, 16, 0xba, 0x81, 16])
            .unwrap();
        dimensions[at + 2] = 0;
        assert!(inspect(&dimensions, || true).is_err());
        for end in [1, 12, data.len() - 1] {
            assert!(inspect(&data[..end], || true).is_err())
        }
    }
    #[test]
    fn w49_webm_synthetic_actual_decoder_and_cancel() {
        #[cfg(windows)]
        let bin = "ffmpeg";
        #[cfg(not(windows))]
        let bin = "/usr/bin/ffmpeg";
        let bytes = Arc::new(clip());
        let m = inspect(&bytes, || true).unwrap();
        let mut count = 0;
        codec::decode(
            std::ffi::OsStr::new(bin),
            bytes.clone(),
            m,
            0.0,
            false,
            || true,
            |rgba| {
                assert_eq!(rgba.len(), 16 * 16 * 4);
                assert!(
                    rgba.chunks_exact(4)
                        .all(|p| p[0] < 5 && p[1] < 5 && p[2] < 5 && p[3] == 255)
                );
                count += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 9);
        let active = std::cell::Cell::new(true);
        let mut seen = 0;
        codec::decode(
            std::ffi::OsStr::new(bin),
            bytes,
            m,
            0.0,
            false,
            || active.get(),
            |_| {
                seen += 1;
                active.set(false);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(seen, 1);
    }
}
