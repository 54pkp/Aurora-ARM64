//! Recorder-only Matroska index. Only borrow offsets into the caller's
//! authenticated image: no URLs, filenames, decompression, or secondary I/O.
//! The recorder uses millisecond VFR timestamps, no B frames, AVC in avcC
//! format, and optionally AAC-LC. No generic Matroska capability is implied.
use crate::mp4::{self, Codec, Movie, Sample, Track};
use std::ops::Range;

type R<T> = Result<T, &'static str>;
const BAD: &str = "Malformed local Matroska recording";
const UNSUPPORTED: &str = "Unsupported local Matroska recording feature";
const CODEC: &str = "Local Matroska preview requires H.264 and optional AAC-LC";
const REVOKED: &str = "Local clip authorization expired";
const SCALE: u32 = 1_000_000; // existing local decoder clock: microseconds
const MAX_TIME: i64 = 365 * 24 * 3_600 * 1_000_000; // local codec clock limit
const SEGMENT: u32 = 0x18538067;
const CLUSTER: u32 = 0x1f43b675;
const INFO: u32 = 0x1549a966;
const TRACKS: u32 = 0x1654ae6b;
const EBML: u32 = 0x1a45dfa3;

#[derive(Clone)]
struct Element {
    id: u32,
    body: Range<usize>,
}

fn vint(bytes: &[u8], keep_marker: bool) -> R<(u64, usize, bool)> {
    let first = *bytes.first().ok_or(BAD)?;
    let n = first.leading_zeros() as usize + 1;
    if n > if keep_marker { 4 } else { 8 } {
        return Err(BAD);
    }
    let head = bytes.get(..n).ok_or(BAD)?;
    let initial = if keep_marker {
        first
    } else {
        first & u8::MAX.checked_shr(n as u32).unwrap_or(0)
    };
    let value = head[1..]
        .iter()
        .fold(u64::from(initial), |v, b| v << 8 | u64::from(*b));
    Ok((value, n, !keep_marker && value == (1u64 << (7 * n)) - 1))
}

struct Reader<'a, F> {
    data: &'a [u8],
    count: usize,
    live: F,
}
impl<'a, F: Fn() -> bool> Reader<'a, F> {
    fn next(&mut self, tail: &mut Range<usize>) -> R<Option<Element>> {
        if tail.is_empty() {
            return Ok(None);
        }
        self.count += 1;
        if self.count > 4 * mp4::MAX_SAMPLES + 128 {
            return Err("Too many local Matroska elements");
        }
        if self.count % 128 == 1 && !(self.live)() {
            return Err(REVOKED);
        }
        let src = self.data.get(tail.clone()).ok_or(BAD)?;
        let (id, n, _) = vint(src, true)?;
        let (size, m, unknown) = vint(&src[n..], false)?;
        let start = tail.start.checked_add(n + m).ok_or(BAD)?;
        let end = if unknown {
            // Non-seekable mux output may have an open Segment. Its containing
            // authorized byte image is the hard end, never another resource.
            if id != u64::from(SEGMENT) {
                return Err(UNSUPPORTED);
            }
            tail.end
        } else {
            start
                .checked_add(usize::try_from(size).map_err(|_| BAD)?)
                .filter(|e| *e <= tail.end)
                .ok_or(BAD)?
        };
        tail.start = end;
        Ok(Some(Element {
            id: id as u32,
            body: start..end,
        }))
    }
    fn bytes(&self, el: &Element) -> &'a [u8] {
        &self.data[el.body.clone()]
    }
    fn uint(&self, el: &Element) -> R<u64> {
        let s = self.bytes(el);
        if !(1..=8).contains(&s.len()) {
            return Err(BAD);
        }
        Ok(s.iter().fold(0u64, |v, b| v << 8 | u64::from(*b)))
    }
    fn float(&self, el: &Element) -> R<f64> {
        let b = self.bytes(el);
        let x = match b.len() {
            4 => f64::from(f32::from_be_bytes(b.try_into().map_err(|_| BAD)?)),
            8 => f64::from_be_bytes(b.try_into().map_err(|_| BAD)?),
            _ => return Err(BAD),
        };
        if !x.is_finite() || x <= 0.0 {
            return Err(BAD);
        }
        Ok(x)
    }
}

fn once<T>(at: &mut Option<T>, value: T) -> R<()> {
    if at.replace(value).is_some() {
        Err(BAD)
    } else {
        Ok(())
    }
}

fn header<F: Fn() -> bool>(r: &mut Reader<'_, F>, mut span: Range<usize>) -> R<()> {
    let mut doc = None;
    while let Some(e) = r.next(&mut span)? {
        match e.id {
            0x4282 => once(&mut doc, r.bytes(&e))?,
            0x42f7 if r.uint(&e)? != 1 => return Err(UNSUPPORTED),
            0x42f2 if r.uint(&e)? > 4 => return Err(UNSUPPORTED),
            0x42f3 if r.uint(&e)? > 8 => return Err(UNSUPPORTED),
            0x4285 if r.uint(&e)? > 4 => return Err(UNSUPPORTED),
            _ => {}
        }
    }
    if doc != Some(b"matroska".as_slice()) {
        return Err(UNSUPPORTED);
    }
    Ok(())
}

struct Info {
    scale_ns: u64,
    end_us: Option<i64>,
}
fn info<F: Fn() -> bool>(r: &mut Reader<'_, F>, mut span: Range<usize>) -> R<Info> {
    let (mut scale, mut duration) = (None, None);
    while let Some(e) = r.next(&mut span)? {
        match e.id {
            0x2ad7b1 => once(&mut scale, r.uint(&e)?)?,
            0x4489 => once(&mut duration, r.float(&e)?)?,
            // Linked/ordered input is not part of an independent recording.
            0x3cb923 | 0x3eb923 | 0x4444 => return Err(UNSUPPORTED),
            _ => {}
        }
    }
    let scale_ns = scale.unwrap_or(1_000_000);
    if !(1_000..=1_000_000_000).contains(&scale_ns) {
        return Err(UNSUPPORTED);
    }
    let end_us = duration
        .map(|v| {
            let us = (v * scale_ns as f64 / 1000.0).round();
            if !(1.0..=MAX_TIME as f64).contains(&us) {
                Err(BAD)
            } else {
                Ok(us as i64)
            }
        })
        .transpose()?;
    Ok(Info { scale_ns, end_us })
}

fn us(tick: i128, scale: u64) -> R<i64> {
    let v = i64::try_from((tick * i128::from(scale)).div_euclid(1000)).map_err(|_| BAD)?;
    if !(-MAX_TIME..=MAX_TIME).contains(&v) {
        return Err(BAD);
    }
    Ok(v)
}

struct Stream {
    track: Track,
    default_us: Option<u32>,
}
fn audio_codec<F: Fn() -> bool>(
    r: &mut Reader<'_, F>,
    mut span: Range<usize>,
    config: &[u8],
) -> R<Codec> {
    let (mut rate, mut channels, mut output) = (None, None, None);
    while let Some(e) = r.next(&mut span)? {
        match e.id {
            0xb5 => once(&mut rate, r.float(&e)?)?,
            0x9f => once(&mut channels, r.uint(&e)?)?,
            0x78b5 => once(&mut output, r.float(&e)?)?,
            _ => {}
        }
    }
    if !(2..=4096).contains(&config.len()) {
        return Err(CODEC);
    }
    let asc = u16::from_be_bytes([config[0], config[1]]);
    let rates = [
        96000u32, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let hz = *rates.get(usize::from((asc >> 7) & 15)).ok_or(CODEC)?;
    let ch = (asc >> 3) & 15;
    if asc >> 11 != 2
        || asc & 7 != 0
        || !(1..=2).contains(&ch)
        || rate.unwrap_or(8000.0) != f64::from(hz)
        || output.is_some_and(|v| v != f64::from(hz))
        || channels.unwrap_or(1) != u64::from(ch)
    {
        return Err(CODEC);
    }
    Ok(Codec::Aac {
        config: config.to_vec(),
        channels: ch,
        rate: hz,
    })
}

fn entry<F: Fn() -> bool>(r: &mut Reader<'_, F>, mut span: Range<usize>) -> R<Stream> {
    let mut codec_delay_ns = None;
    let (mut id, mut kind, mut name, mut private, mut video, mut audio, mut default_ns) =
        (None, None, None, None, None, None, None);
    while let Some(e) = r.next(&mut span)? {
        match e.id {
            0xd7 => once(&mut id, u32::try_from(r.uint(&e)?).map_err(|_| BAD)?)?,
            0x83 => once(&mut kind, r.uint(&e)?)?,
            0x86 => once(&mut name, r.bytes(&e))?,
            0x63a2 => once(&mut private, r.bytes(&e))?,
            0xe0 => once(&mut video, e.body)?,
            0xe1 => once(&mut audio, e.body)?,
            0x23e383 => once(&mut default_ns, r.uint(&e)?)?,
            // Do not silently misinterpret transformed blocks or timing.
            0x6d80 | 0xe2 | 0x6624 | 0x7446 => return Err(UNSUPPORTED),
            0x23314f if r.float(&e)? != 1.0 => return Err(UNSUPPORTED),
            0x56aa => once(&mut codec_delay_ns, r.uint(&e)?)?,
            0x537f | 0x56bb if r.uint(&e)? != 0 => return Err(UNSUPPORTED),
            0xb9 if r.uint(&e)? == 0 => return Err(UNSUPPORTED),
            _ => {}
        }
    }
    let conf = private.ok_or(CODEC)?;
    let mut default_us = default_ns
        .map(|x| u32::try_from(x / 1000).ok().filter(|d| *d > 0).ok_or(BAD))
        .transpose()?;
    let (codec, w, h) = match (kind, name, video, audio) {
        (Some(1), Some(b"V_MPEG4/ISO/AVC"), Some(mut v), None) => {
            if conf.len() > 65535 || conf.first() != Some(&1) {
                return Err(CODEC);
            }
            let codec = mp4::parse_avcc(conf).ok_or(CODEC)?;
            let (mut w, mut h) = (None, None);
            while let Some(e) = r.next(&mut v)? {
                match e.id {
                    0xb0 => once(&mut w, u32::try_from(r.uint(&e)?).map_err(|_| BAD)?)?,
                    0xba => once(&mut h, u32::try_from(r.uint(&e)?).map_err(|_| BAD)?)?,
                    _ => {}
                }
            }
            (codec, w.ok_or(BAD)?, h.ok_or(BAD)?)
        }
        (Some(2), Some(b"A_AAC"), None, Some(a)) => {
            let codec = audio_codec(r, a, conf)?;
            if let Codec::Aac { rate, .. } = &codec {
                default_us.get_or_insert((1024u64 * u64::from(SCALE) / u64::from(*rate)) as u32);
            }
            (codec, 0, 0)
        }
        _ => return Err(CODEC),
    };
    let mut track = Track::local_index(id.ok_or(BAD)?, SCALE, codec, w, h).ok_or(BAD)?;
    // CodecDelay is nanoseconds, not TimestampScale units. Preserve AAC
    // priming on the common timeline via the existing edit-delay field.
    let ns = codec_delay_ns.unwrap_or(0);
    if ns > 1_000_000_000 || (ns != 0 && !track.is_audio()) {
        return Err(UNSUPPORTED);
    }
    track.delay = (ns / 1000) as i64;
    Ok(Stream { track, default_us })
}

fn tracks<F: Fn() -> bool>(r: &mut Reader<'_, F>, mut span: Range<usize>) -> R<Vec<Stream>> {
    let mut streams: Vec<Stream> = Vec::new();
    while let Some(e) = r.next(&mut span)? {
        if e.id != 0xae {
            continue;
        }
        if streams.len() >= 2 {
            return Err(CODEC);
        }
        let s = entry(r, e.body)?;
        if streams
            .iter()
            .any(|p| p.track.id == s.track.id || p.track.is_video() == s.track.is_video())
        {
            return Err(CODEC);
        }
        streams.push(s);
    }
    if !streams.iter().any(|t| t.track.is_video()) {
        return Err(CODEC);
    }
    Ok(streams)
}

struct Block {
    bytes: Range<usize>,
    // SimpleBlock has its own keyframe flag. BlockGroup uses ReferenceBlock.
    independent: Option<bool>,
    duration: Option<u64>,
}
fn group<F: Fn() -> bool>(r: &mut Reader<'_, F>, mut span: Range<usize>) -> R<Block> {
    let (mut block, mut duration, mut referenced) = (None, None, false);
    while let Some(e) = r.next(&mut span)? {
        match e.id {
            0xa1 => once(&mut block, e.body)?,
            0x9b => once(&mut duration, r.uint(&e)?)?,
            0xfb => {
                r.uint(&e)?;
                referenced = true;
            }
            0xa4 | 0x75a1 | 0x75a2 | 0x8e | 0x6fab => return Err(UNSUPPORTED),
            _ => {}
        }
    }
    Ok(Block {
        bytes: block.ok_or(BAD)?,
        independent: Some(!referenced),
        duration,
    })
}

fn append(bytes: &[u8], src: Block, cluster: u64, info: &Info, streams: &mut [Stream]) -> R<()> {
    let b = &bytes[src.bytes.clone()];
    let (id, n, reserved) = vint(b, false)?;
    if reserved || id == 0 {
        return Err(BAD);
    }
    let at = n + 3;
    let head = b.get(n..at).ok_or(BAD)?;
    let flags = head[2];
    // No lacing, invisible frames, or reserved flag transformations. Native
    // FFmpeg writes one AVC/AAC access unit per block and explicitly -bf 0.
    if flags & 0x7e != 0 || (src.independent.is_some() && flags & 0x81 != 0) {
        return Err(UNSUPPORTED);
    }
    let key = src.independent.unwrap_or(flags & 0x80 != 0);
    let size = b.len() - at;
    if size == 0 || size > crate::local_codec::MAX_ACCESS_UNIT {
        return Err(BAD);
    }
    let stream = streams
        .iter_mut()
        .find(|t| u64::from(t.track.id) == id)
        .ok_or(BAD)?;
    let pts = us(
        i128::from(cluster) + i128::from(i16::from_be_bytes([head[0], head[1]])),
        info.scale_ns,
    )?;
    let duration = src
        .duration
        .map(|d| {
            let raw = us(i128::from(d), info.scale_ns)?;
            u32::try_from(raw).ok().filter(|n| *n > 0).ok_or(BAD)
        })
        .transpose()?
        .unwrap_or(0);
    if let Some(prev) = stream.track.samples.last_mut() {
        // Container order is decode order. For the recorder (-bf 0) PTS
        // is DTS; never sort/rebase or manufacture an interval on rollback.
        if pts <= prev.dts {
            return Err(UNSUPPORTED);
        }
        if prev.duration == 0 {
            prev.duration = u32::try_from(pts - prev.dts).map_err(|_| BAD)?;
        }
    } else if stream.track.is_video() && (!key || pts < 0) {
        return Err(BAD);
    }
    stream.track.samples.push(Sample {
        offset: src.bytes.start + at,
        size,
        dts: pts,
        cts: 0,
        duration,
        key: key || stream.track.is_audio(),
    });
    Ok(())
}

fn cluster<F: Fn() -> bool>(
    r: &mut Reader<'_, F>,
    mut span: Range<usize>,
    i: &Info,
    s: &mut [Stream],
    total: &mut usize,
) -> R<()> {
    let mut clock = None;
    while let Some(e) = r.next(&mut span)? {
        let packet = match e.id {
            0xe7 => {
                once(&mut clock, r.uint(&e)?)?;
                continue;
            }
            0xa3 => Block {
                bytes: e.body,
                independent: None,
                duration: None,
            },
            0xa0 => group(r, e.body)?,
            0xaf | 0x5854 => return Err(UNSUPPORTED),
            _ => continue,
        };
        if *total >= mp4::MAX_SAMPLES {
            return Err("Too many local Matroska samples");
        }
        append(r.data, packet, clock.ok_or(BAD)?, i, s)?;
        *total += 1;
    }
    clock.ok_or(BAD)?;
    Ok(())
}

fn finish(mut streams: Vec<Stream>, info: &Info) -> R<Movie> {
    let mut movie = Movie::default();
    for mut s in streams.drain(..) {
        let last = s.track.samples.last_mut().ok_or(BAD)?;
        if last.duration == 0 {
            // Matroska Duration covers the whole presentation (possibly
            // including an audio tail). Prefer actual per-track packet/default
            // durations when available; never concoct an FPS for VFR media.
            last.duration = s
                .default_us
                .or_else(|| {
                    u32::try_from(info.end_us?.checked_sub(last.dts)?)
                        .ok()
                        .filter(|v| *v != 0)
                })
                .ok_or("Local Matroska has no terminal packet duration")?;
        }
        let end = last
            .dts
            .checked_add(i64::from(last.duration))
            .and_then(|v| v.checked_sub(s.track.delay))
            .filter(|x| (1..=MAX_TIME).contains(x))
            .ok_or(BAD)?;
        s.track.duration = u64::try_from(end).map_err(|_| BAD)?;
        movie.tracks.push(s.track);
    }
    Ok(movie)
}

pub(super) fn parse(data: &[u8], live: impl Fn() -> bool) -> R<Movie> {
    if data.is_empty() || data.len() as u64 > super::LOCAL_MAX_BYTES {
        return Err(BAD);
    }
    if !live() {
        return Err(REVOKED);
    }
    let mut r = Reader {
        data,
        count: 0,
        live,
    };
    let mut root = 0..data.len();
    let h = r.next(&mut root)?.filter(|e| e.id == EBML).ok_or(BAD)?;
    header(&mut r, h.body)?;
    let mut segment = r
        .next(&mut root)?
        .filter(|e| e.id == SEGMENT)
        .ok_or(BAD)?
        .body;
    // Reject concatenated/overlaid segments; never resolve SeekHead pointers.
    if !root.is_empty() {
        return Err(UNSUPPORTED);
    }
    let (mut meta, mut streams, mut total) = (None, None, 0);
    while let Some(e) = r.next(&mut segment)? {
        match e.id {
            INFO => once(&mut meta, info(&mut r, e.body)?)?,
            TRACKS => once(&mut streams, tracks(&mut r, e.body)?)?,
            CLUSTER => cluster(
                &mut r,
                e.body,
                meta.as_ref().ok_or(BAD)?,
                streams.as_deref_mut().ok_or(BAD)?,
                &mut total,
            )?,
            // SeekHead, Tags, Cues, Void and CRC are inert sized metadata.
            // Never follow a path or offset nominated by any of them.
            0x114d9b74 | 0x1254c367 | 0x1c53bb6b | 0xec | 0xbf => {}
            _ => return Err(UNSUPPORTED),
        }
    }
    if !(r.live)() {
        return Err(REVOKED);
    }
    finish(streams.ok_or(BAD)?, &meta.ok_or(BAD)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: u32, data: &[u8]) -> Vec<u8> {
        let raw = id.to_be_bytes();
        let mut out = raw[(id.leading_zeros() / 8) as usize..].to_vec();
        let size = data.len() as u64;
        let n = (1..=8).find(|n| size < (1u64 << (7 * n)) - 1).unwrap();
        out.extend_from_slice(&(size | (1u64 << (7 * n))).to_be_bytes()[8 - n..]);
        out.extend_from_slice(data);
        out
    }
    fn u(id: u32, value: u64) -> Vec<u8> {
        let bytes = value.to_be_bytes();
        el(id, &bytes[((value.leading_zeros() / 8) as usize).min(7)..])
    }
    // A hand-authored 16x16 baseline I_PCM picture (flat luma and neutral
    // chroma). These are grammar fields, not bytes taken from recorded media.
    const SPS: &[u8] = &[0x67, 66, 0, 10, 244, 242];
    const PPS: &[u8] = &[0x68, 206, 60, 128];
    fn avcc() -> Vec<u8> {
        let mut x = vec![1, 66, 0, 10, 0xff, 0xe1, 0, SPS.len() as u8];
        x.extend_from_slice(SPS);
        x.extend([1, 0, PPS.len() as u8]);
        x.extend_from_slice(PPS);
        x
    }
    fn gray(luma: u8) -> Vec<u8> {
        let mut nal = vec![0x65, 184, 64, 160, 208];
        nal.resize(nal.len() + 256, luma);
        nal.resize(nal.len() + 128, 128);
        nal.push(128);
        let mut out = (nal.len() as u32).to_be_bytes().to_vec();
        out.extend(nal);
        out
    }
    // Raw AAC-LC CPE with two empty long-window spectra, then ID_END.
    // Bit lengths come from the syntax; PCM is silence.
    fn silent_aac() -> Vec<u8> {
        let mut bits = Vec::new();
        let mut put = |n: u32, v: u32| {
            for i in (0..n).rev() {
                bits.push(((v >> i) & 1) as u8)
            }
        };
        put(3, 1);
        put(4, 0);
        put(1, 0);
        for _ in 0..2 {
            put(8, 100);
            put(1, 0);
            put(2, 0);
            put(1, 0);
            put(6, 0);
            put(1, 0);
            put(1, 0);
            put(1, 0);
            put(1, 0);
        }
        put(3, 7);
        while bits.len() % 8 != 0 {
            bits.push(0);
        }
        bits.chunks_exact(8)
            .map(|b| b.iter().fold(0u8, |v, n| (v << 1) | *n))
            .collect()
    }
    fn payload(id: u8, delta: i16, flags: u8, au: &[u8]) -> Vec<u8> {
        let mut x = vec![0x80 | id];
        x.extend(delta.to_be_bytes());
        x.push(flags);
        x.extend_from_slice(au);
        x
    }
    struct Case<'a> {
        codec: &'a [u8],
        audio: Option<(&'a [u8], &'a [u8])>,
        flags: u8,
        delta: i16,
        transform: bool,
        audio_delay_ns: u64,
        unknown_segment: bool,
    }
    impl Default for Case<'_> {
        fn default() -> Self {
            Self {
                codec: b"V_MPEG4/ISO/AVC",
                audio: None,
                flags: 0x80,
                delta: 37,
                transform: false,
                audio_delay_ns: 0,
                unknown_segment: false,
            }
        }
    }
    fn mk(c: Case<'_>) -> Vec<u8> {
        let mut buf = el(
            EBML,
            &[u(0x42f7, 1), el(0x4282, b"matroska"), u(0x4285, 2)].concat(),
        );
        let info = el(
            INFO,
            &[u(0x2ad7b1, 1_000_000), el(0x4489, &125.0f64.to_be_bytes())].concat(),
        );
        let mut vt = [
            u(0xd7, 1),
            u(0x73c5, 1),
            u(0x83, 1),
            el(0x86, c.codec),
            el(0x63a2, &avcc()),
            u(0x23e383, 33_333_333),
            el(0xe0, &[u(0xb0, 16), u(0xba, 16)].concat()),
        ]
        .concat();
        if c.transform {
            vt.extend(el(0x6d80, &[]));
        }
        let mut ts = el(0xae, &vt);
        if let Some((asc, _)) = c.audio {
            ts.extend(el(
                0xae,
                &[
                    u(0xd7, 2),
                    u(0x83, 2),
                    el(0x86, b"A_AAC"),
                    u(0x56aa, c.audio_delay_ns),
                    el(0x63a2, asc),
                    el(
                        0xe1,
                        &[el(0xb5, &48000.0f64.to_be_bytes()), u(0x9f, 2)].concat(),
                    ),
                ]
                .concat(),
            ));
        }
        let mut first = [u(0xe7, 0), el(0xa3, &payload(1, 0, c.flags, &gray(126)))].concat();
        if let Some((_, aud)) = c.audio {
            first.extend(el(0xa3, &payload(2, 21, 0x80, aud)));
        }
        first.extend(el(
            0xa0,
            &[
                el(0xa1, &payload(1, c.delta, 0, &gray(80))),
                el(0xfb, &[0xdb]),
            ]
            .concat(),
        ));
        let second = [
            u(0xe7, 128),
            el(
                0xa0,
                &[el(0xa1, &payload(1, -16, 0, &gray(160))), u(0x9b, 13)].concat(),
            ),
        ]
        .concat();
        let s = [
            info,
            el(TRACKS, &ts),
            el(CLUSTER, &first),
            el(CLUSTER, &second),
        ]
        .concat();
        if c.unknown_segment {
            buf.extend(SEGMENT.to_be_bytes());
            buf.extend([0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
            buf.extend(s);
        } else {
            buf.extend(el(SEGMENT, &s));
        }
        buf
    }

    #[test]
    fn recorder_keeps_ticket_pts_offsets_and_seek_keys() {
        let audio = silent_aac();
        for a in [None, Some((&[0x11, 0x90][..], audio.as_slice()))] {
            let file = mk(Case {
                audio: a,
                unknown_segment: a.is_some(),
                ..Case::default()
            });
            let movie = parse(&file, || true).unwrap();
            let v = movie.video().unwrap();
            assert_eq!(
                (v.width, v.height, v.duration, v.timescale),
                (16, 16, 125_000, SCALE)
            );
            assert!(crate::local_playback::validate_access_units(
                v,
                &file,
                || true
            ));
            let shape: Vec<_> = v
                .samples
                .iter()
                .map(|s| (s.dts, s.cts, s.duration, s.key))
                .collect();
            assert_eq!(
                shape,
                vec![
                    (0, 0, 37_000, true),
                    (37_000, 0, 75_000, false),
                    (112_000, 0, 13_000, true)
                ]
            );
            for (&y, s) in [126, 80, 160].iter().zip(&v.samples) {
                assert_eq!(&file[s.offset..s.offset + s.size], gray(y));
            }
            for (target, idx) in [
                (36_999, 0),
                (40_000, 0),
                (111_999, 0),
                (112_000, 2),
                (124_999, 2),
            ] {
                assert_eq!(
                    v.samples.iter().rposition(|s| s.key && s.dts <= target),
                    Some(idx)
                );
            }
            if a.is_some() {
                let s = &movie.audio().unwrap().samples[0];
                assert_eq!((s.dts, s.duration), (21_000, 21_333));
                assert_eq!(&file[s.offset..s.offset + s.size], audio.as_slice());
            } else {
                assert!(movie.audio().is_none());
            }
        }
    }

    #[test]
    fn fails_closed_on_other_codec_lacing_transform_backward_time_and_revocation() {
        for c in [
            Case {
                codec: b"V_MPEG4/ISO/ASP",
                ..Case::default()
            },
            Case {
                flags: 0x82,
                ..Case::default()
            },
            Case {
                transform: true,
                ..Case::default()
            },
            Case {
                delta: -1,
                ..Case::default()
            },
            Case {
                flags: 0,
                ..Case::default()
            },
            Case {
                audio: Some((&[0x11, 0x88], &[0])),
                ..Case::default()
            },
        ] {
            assert!(parse(&mk(c), || true).is_err());
        }
        let f = mk(Case::default());
        assert!(parse(&f[..f.len() - 1], || true).is_err());
        assert!(parse(&[f.as_slice(), f.as_slice()].concat(), || true).is_err());
        let calls = std::cell::Cell::new(0);
        assert_eq!(
            parse(&f, || {
                calls.set(calls.get() + 1);
                calls.get() < 3
            })
            .unwrap_err(),
            REVOKED
        );
        assert!(vint(&[0], false).is_err());
        assert!(vint(&[0x1, 0], false).is_err());
    }

    #[test]
    fn aac_delay_preserves_shared_clock_and_negative_priming_time() {
        let aud = silent_aac();
        let f = mk(Case {
            audio: Some((&[0x11, 0x90], &aud)),
            audio_delay_ns: 21_333_333,
            ..Case::default()
        });
        let m = parse(&f, || true).unwrap();
        let t = m.audio().unwrap();
        assert_eq!(
            (t.samples[0].dts, t.delay, t.duration),
            (21_000, 21_333, 21_000)
        );
        assert_eq!(t.pts(&t.samples[0]), -333.0 / 1_000_000.0);
        assert_eq!(m.video().unwrap().samples[0].dts, 0);
    }

    #[test]
    fn stops_before_exceeding_packet_or_element_limits() {
        let b = [u(0xe7, 0), el(0xa3, &payload(1, 0, 0x80, &gray(126)))].concat();
        let mut r = Reader {
            data: &b,
            count: 0,
            live: || true,
        };
        let mut limit = mp4::MAX_SAMPLES;
        let i = Info {
            scale_ns: 1_000_000,
            end_us: None,
        };
        assert!(cluster(&mut r, 0..b.len(), &i, &mut [], &mut limit).is_err());
        assert_eq!(limit, mp4::MAX_SAMPLES);
        r.count = 4 * mp4::MAX_SAMPLES + 128;
        assert!(r.next(&mut (0..b.len())).is_err());
        assert!(us(i128::from(u64::MAX), 1_000_000_000).is_err());
    }

    #[test]
    #[cfg(aurora_codec_fixture)]
    fn recorder_matroska_decodes_real_synthetic_seek_key_and_silent_aac_in_memory() {
        use crate::local_codec::{Decoder, Frame, Receive, Send};
        unsafe extern "C" {
            fn aurora_codec_test_aac(
                asc: *mut u8,
                n: *mut usize,
                au: *mut u8,
                m: *mut usize,
            ) -> i32;
        }
        let mut cfg = [0u8; 4096];
        let mut audio = [0u8; 4096];
        let (mut n, mut m) = (cfg.len(), audio.len());
        // SAFETY: the CI-only encoder receives both buffer capacities and
        // writes only a packet generated from newly initialized silence.
        assert_eq!(
            unsafe { aurora_codec_test_aac(cfg.as_mut_ptr(), &mut n, audio.as_mut_ptr(), &mut m) },
            0
        );
        let file = mk(Case {
            audio: Some((&cfg[..n], &audio[..m])),
            ..Case::default()
        });
        let movie = parse(&file, || true).unwrap();
        for track in &movie.tracks {
            let s = if track.is_video() {
                &track.samples[2]
            } else {
                &track.samples[0]
            };
            let raw = &file[s.offset..s.offset + s.size];
            let mut ab = Vec::new();
            let (mut d, packet) = match &track.codec {
                Codec::H264 { nal_len, sps, pps } => {
                    mp4::annex_b(raw, *nal_len, Some((sps, pps)), &mut ab);
                    (Decoder::h264().unwrap(), ab.as_slice())
                }
                Codec::Aac { config, .. } => (Decoder::aac(config).unwrap(), raw),
                _ => unreachable!(),
            };
            assert_eq!(
                d.submit(packet, Some(s.dts), Some(s.dts)).unwrap(),
                Send::Accepted
            );
            let mut count = 0;
            for i in 0..3 {
                loop {
                    match d.receive().unwrap() {
                        Receive::Frame(Frame::Video(v)) => {
                            assert_eq!((v.pts_us, v.width, v.height), (Some(112_000), 16, 16));
                            assert_eq!(v.rgba.len(), 16 * 16 * 4);
                            count += 1;
                        }
                        Receive::Frame(Frame::Audio(a)) => {
                            if count == 0 {
                                assert_eq!(a.pts_us, Some(21_000));
                            }
                            assert_eq!((a.rate, a.channels), (48000, 2));
                            assert!(!a.pcm.is_empty());
                            assert!(a.pcm.iter().all(|v| v.is_finite() && v.abs() < 0.01));
                            count += 1;
                        }
                        Receive::NeedInput | Receive::End => break,
                    }
                }
                if count > 0 {
                    break;
                }
                if i < 2 {
                    d.finish().unwrap();
                }
            }
            assert!(count > 0);
        }
    }
}
