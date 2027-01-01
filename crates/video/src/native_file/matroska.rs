//! Recorder-only Matroska index. Borrow offsets into the caller's
//! authenticated image or make a bounded, untrusted descriptor index whose
//! exact observed bytes must match the later complete verification stream.
//! No URLs, filenames, decompression, or secondary resource I/O.
//! The recorder uses millisecond VFR timestamps, no B frames, AVC in avcC
//! format, and optionally AAC-LC. No generic Matroska capability is implied.
use crate::mp4::{self, Codec, Movie, Sample, Track};
use std::ops::Range;
use std::io::{Read, Seek, SeekFrom};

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

const INDEX_PAGE_BYTES: usize = 64 * 1024;
const MAX_PROOF_BYTES: usize = 32 * 1024 * 1024;
const MAX_PROOF_SPANS: usize = 1_500_000;
const MAX_WINDOW_BYTES: usize = 96 * 1024 * 1024;

trait IndexRead {
    fn read_at(&mut self, at: usize, out: &mut [u8]) -> R<()>;
}
struct SliceIndex<'a>(&'a [u8]);
impl IndexRead for SliceIndex<'_> {
    fn read_at(&mut self, at: usize, out: &mut [u8]) -> R<()> {
        out.copy_from_slice(self.0.get(at..at.checked_add(out.len()).ok_or(BAD)?).ok_or(BAD)?);
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ProofSpan { offset: usize, begin: usize, len: usize }

/// Compact, bounded actual index reads. No digest substitute and no payload
/// allocation scaled to logical file size. Overlaps are checked independently.
pub(super) struct IndexProof {
    spans: Vec<ProofSpan>,
    bytes: Vec<u8>,
}
fn bounded_grow<T>(v: &mut Vec<T>, additional: usize, limit: usize) -> R<()> {
    let need = v.len().checked_add(additional).filter(|n| *n <= limit)
        .ok_or("Local Matroska bounded index/window limit exceeded")?;
    if need > v.capacity() {
        let cap = v.capacity().saturating_mul(2).max(need).min(limit);
        v.try_reserve_exact(cap - v.len()).map_err(|_| "Local Matroska allocation failed")?;
    }
    Ok(())
}
impl IndexProof {
    fn new() -> Self { Self { spans: Vec::new(), bytes: Vec::new() } }
    fn record(&mut self, offset: usize, data: &[u8]) -> R<()> {
        if data.is_empty() { return Ok(()); }
        bounded_grow(&mut self.bytes, data.len(), MAX_PROOF_BYTES)?;
        let begin = self.bytes.len();
        // Coalesce truly adjacent observations, not identical or overlapping
        // ranges. A changed overlapping header must be detected at verification.
        if let Some(last) = self.spans.last_mut()
            && last.offset.checked_add(last.len) == Some(offset)
            && last.begin.checked_add(last.len) == Some(begin) {
            last.len = last.len.checked_add(data.len()).ok_or(BAD)?;
        } else {
            bounded_grow(&mut self.spans, 1, MAX_PROOF_SPANS)?;
            self.spans.push(ProofSpan { offset, begin, len: data.len() });
        }
        self.bytes.extend_from_slice(data);
        Ok(())
    }
    fn sort(&mut self) { self.spans.sort_unstable_by_key(|span| span.offset); }
}

struct DescriptorIndex<'a, S> {
    source: &'a mut S,
    len: usize,
    page: Vec<u8>,
    page_at: Option<usize>,
    proof: IndexProof,
}
impl<S: Read + Seek> IndexRead for DescriptorIndex<'_, S> {
    fn read_at(&mut self, at: usize, out: &mut [u8]) -> R<()> {
        let end = at.checked_add(out.len()).filter(|n| *n <= self.len).ok_or(BAD)?;
        let mut pos = at;
        while pos < end {
            let page_at = pos / INDEX_PAGE_BYTES * INDEX_PAGE_BYTES;
            if self.page_at != Some(page_at) {
                let size = INDEX_PAGE_BYTES.min(self.len - page_at);
                self.page.resize(size, 0);
                self.source.seek(SeekFrom::Start(page_at as u64)).map_err(|_| BAD)?;
                self.source.read_exact(&mut self.page).map_err(|_| BAD)?;
                self.page_at = Some(page_at);
            }
            let in_page = pos - page_at;
            let take = (end - pos).min(self.page.len() - in_page);
            out[pos - at..pos - at + take].copy_from_slice(&self.page[in_page..in_page + take]);
            pos += take;
        }
        self.proof.record(at, out)
    }
}

struct Reader<'a, F> {
    data: &'a mut dyn IndexRead,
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
        let mut header = [0u8; 12]; // 4-byte ID + 8-byte size, never body-sized
        let nread = tail.len().min(header.len());
        self.data.read_at(tail.start, &mut header[..nread])?;
        let src = &header[..nread];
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
    fn bytes(&mut self, el: &Element, max: usize) -> R<Vec<u8>> {
        if el.body.len() > max { return Err(BAD); }
        let mut out = vec![0; el.body.len()];
        self.data.read_at(el.body.start, &mut out)?;
        Ok(out)
    }
    fn uint(&mut self, el: &Element) -> R<u64> {
        if !(1..=8).contains(&el.body.len()) { return Err(BAD); }
        let mut raw = [0u8; 8];
        self.data.read_at(el.body.start, &mut raw[8 - el.body.len()..])?;
        Ok(u64::from_be_bytes(raw))
    }
    fn float(&mut self, el: &Element) -> R<f64> {
        let b = self.bytes(el, 8)?;
        let x = match b.len() {
            4 => f64::from(f32::from_be_bytes(b.as_slice().try_into().map_err(|_| BAD)?)),
            8 => f64::from_be_bytes(b.as_slice().try_into().map_err(|_| BAD)?),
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
            0x4282 => once(&mut doc, r.bytes(&e, 16)?)?,
            0x42f7 if r.uint(&e)? != 1 => return Err(UNSUPPORTED),
            0x42f2 if r.uint(&e)? > 4 => return Err(UNSUPPORTED),
            0x42f3 if r.uint(&e)? > 8 => return Err(UNSUPPORTED),
            0x4285 if r.uint(&e)? > 4 => return Err(UNSUPPORTED),
            _ => {}
        }
    }
    if doc.as_deref() != Some(b"matroska".as_slice()) {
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
            0x86 => once(&mut name, r.bytes(&e, 32)?)?,
            0x63a2 => once(&mut private, r.bytes(&e, 65535)?)?,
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
    let (codec, w, h) = match (kind, name.as_deref(), video, audio) {
        (Some(1), Some(b"V_MPEG4/ISO/AVC"), Some(mut v), None) => {
            if conf.len() > 65535 || conf.first() != Some(&1) {
                return Err(CODEC);
            }
            let codec = mp4::parse_avcc(&conf).ok_or(CODEC)?;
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
            let codec = audio_codec(r, a, &conf)?;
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

fn append<F: Fn() -> bool>(r: &mut Reader<'_, F>, src: Block, cluster: u64, info: &Info, streams: &mut [Stream]) -> R<()> {
    let mut raw = [0u8; 11]; // at most track vint (8), timestamp (2), flags (1)
    let nread = src.bytes.len().min(raw.len());
    r.data.read_at(src.bytes.start, &mut raw[..nread])?;
    let b = &raw[..nread];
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
    let size = src.bytes.len().checked_sub(at).ok_or(BAD)?;
    if size == 0 || size > crate::local_codec::MAX_ACCESS_UNIT {
        return Err(BAD);
    }
    let stream = streams
        .iter_mut()
        .find(|t| u64::from(t.track.id) == id)
        .ok_or(BAD)?;
    let tick = i128::from(cluster) + i128::from(i16::from_be_bytes([head[0], head[1]]));
    let pts = us(tick, info.scale_ns)?;
    let duration = src
        .duration
        .map(|d| {
            // Quantize both endpoints on the same clock. Flooring the
            // length alone can leave a false one-microsecond hole before
            // a successor whose source timestamp is exactly this endpoint.
            let end = us(tick + i128::from(d), info.scale_ns)?;
            let raw = end.checked_sub(pts).ok_or(BAD)?;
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
        append(r, packet, clock.ok_or(BAD)?, i, s)?;
        *total += 1;
    }
    clock.ok_or(BAD)?;
    Ok(())
}

fn finish(mut streams: Vec<Stream>, info: &Info) -> R<Movie> {
    let mut movie = Movie::default();
    let video_only = streams.len() == 1 && streams[0].track.is_video();
    for mut s in streams.drain(..) {
        let is_video = s.track.is_video();
        let last = s.track.samples.last_mut().ok_or(BAD)?;
        if last.duration == 0 {
            if let Some(duration) = s.default_us {
                // Track DefaultDuration is independent of the other track.
                // AAC's known access-unit duration also arrives here.
                last.duration = duration;
            } else if video_only {
                // Without another track, Segment Duration describes the
                // video presentation. Preserve the single-track fallback.
                last.duration = u32::try_from(
                    info.end_us
                        .and_then(|end| end.checked_sub(last.dts))
                        .ok_or("Local Matroska has no terminal packet duration")?,
                )
                .ok()
                .filter(|v| *v != 0)
                .ok_or("Local Matroska has no terminal packet duration")?;
            } else if !is_video {
                return Err("Local Matroska has no terminal packet duration");
            }
            // In A/V media Segment Duration has no video-track provenance.
            // Leave the final video duration unknown (zero): its PTS bounds
            // earlier pictures, but gives no positive span for this picture.
            // In particular, never use an AAC tail or infer a fixed VFR rate.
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
    parse_index(&mut SliceIndex(data), data.len(), live)
}

fn parse_index(data: &mut dyn IndexRead, len: usize, live: impl Fn() -> bool) -> R<Movie> {
    if len == 0 || !live() { return Err(REVOKED); }
    let mut r = Reader { data, count: 0, live };
    let mut root = 0..len;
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

/// The descriptor pre-index is only a bounded structural observation. None
/// of its bytes becomes a decoder input until the complete caller hash pass
/// proves the same header/metadata/packet index and captures the packet bytes.
pub(super) fn descriptor_index<S: Read + Seek>(source: &mut S, len: usize,
    live: impl Fn() -> bool) -> R<(Movie, IndexProof)> {
    if len == 0 || len as u64 > super::LOCAL_MANAGED_MAX_FILE_BYTES { return Err(BAD); }
    let mut reader = DescriptorIndex {
        source, len, page: Vec::with_capacity(INDEX_PAGE_BYTES), page_at: None, proof: IndexProof::new(),
    };
    let movie = parse_index(&mut reader, len, live)?;
    reader.proof.sort();
    Ok((movie, reader.proof))
}

#[derive(Clone, Copy)]
struct PacketRange { source: usize, size: usize, packed: usize }

#[derive(Clone, Copy)]
struct VideoRange { source: usize, size: usize }

/// Streaming equivalent of the private image path's complete_nals: no
/// unvalidated AVC access unit anywhere in a managed recording, even outside
/// the retained time window. Only a length prefix and one header are retained.
#[derive(Default)]
struct NalCheck {
    prefix: usize,
    length: u32,
    remaining: usize,
    header: bool,
    seen: bool,
}
impl NalCheck {
    fn observe(&mut self, mut data: &[u8], width: usize) -> bool {
        if !(1..=4).contains(&width) { return false; }
        while !data.is_empty() {
            if self.remaining == 0 {
                self.length = (self.length << 8) | u32::from(data[0]);
                self.prefix += 1;
                data = &data[1..];
                if self.prefix == width {
                    if self.length == 0 || self.length as usize > crate::local_codec::MAX_ACCESS_UNIT {
                        return false;
                    }
                    self.remaining = self.length as usize;
                    self.prefix = 0;
                    self.length = 0;
                    self.header = true;
                }
            } else {
                if self.header {
                    if data[0] & 0x80 != 0 || data[0] & 0x1f == 0 { return false; }
                    self.header = false;
                    self.seen = true;
                }
                let take = self.remaining.min(data.len());
                self.remaining -= take;
                data = &data[take..];
            }
        }
        true
    }
    fn complete(&self) -> bool { self.seen && self.remaining == 0 && self.prefix == 0 && !self.header }
}

pub(super) struct Window {
    pub(super) movie: Movie,
    bytes: Vec<u8>,
    ranges: Vec<PacketRange>,
    video_ranges: Vec<VideoRange>,
    nal_width: usize,
    full: Option<PacketHashes>,
}
fn video_ranges(video: &Track, len: usize, nal_width: usize, live: impl Fn() -> bool) -> R<Vec<VideoRange>> {
    if !(1..=4).contains(&nal_width) || !video.samples.first().is_some_and(|s| s.key) {
        return Err(BAD);
    }
    let mut video_ranges = Vec::new();
    bounded_grow(&mut video_ranges, video.samples.len(), mp4::MAX_SAMPLES)?;
    let mut previous_end = 0;
    for sample in &video.samples {
        if !live() { return Err(REVOKED); }
        if sample.size == 0 || sample.size > crate::local_codec::MAX_ACCESS_UNIT || sample.offset < previous_end {
            return Err(BAD);
        }
        previous_end = sample.offset.checked_add(sample.size).filter(|end| *end <= len).ok_or(BAD)?;
        video_ranges.push(VideoRange { source: sample.offset, size: sample.size });
    }
    Ok(video_ranges)
}

// Only source offsets and one SHA-256 per access unit survive full verification.
pub(super) struct PacketIndex {
    ranges: Vec<PacketRange>,
    digests: Vec<[u8; 32]>,
}

impl PacketIndex {
    pub(super) fn digest(&self, at: usize, size: usize) -> Option<&[u8; 32]> {
        let i = self.ranges.binary_search_by_key(&at, |r| r.source).ok()?;
        (self.ranges[i].size == size).then(|| &self.digests[i])
    }

    /// No read-ahead across source samples, including when scrubbing backwards.
    /// Compare owned bytes against the entry witnessed by the publication scan.
    pub(super) fn read<S: Read + Seek>(&self, source: &mut S, sample: &Sample,
        scratch: &mut Vec<u8>, live: &dyn Fn() -> bool) -> R<()> {
        use sha2::{Digest, Sha256};
        let tag = self.digest(sample.offset, sample.size).ok_or(BAD)?;
        if !live() || sample.size == 0 || sample.size > crate::local_codec::MAX_ACCESS_UNIT { return Err(REVOKED); }
        scratch.clear();
        scratch.try_reserve_exact(sample.size).map_err(|_| BAD)?;
        scratch.resize(sample.size, 0);
        source.seek(SeekFrom::Start(sample.offset as u64)).map_err(|_| BAD)?;
        for part in scratch.chunks_mut(INDEX_PAGE_BYTES) {
            if !live() { return Err(REVOKED); }
            source.read_exact(part).map_err(|_| BAD)?;
        }
        let observed: [u8;32] = Sha256::digest(&scratch[..]).into();
        if observed != *tag || !live() { return Err(REVOKED); }
        Ok(())
    }
}

struct PacketHashes {
    active: sha2::Sha256,
    complete: Vec<[u8; 32]>,
}

fn full_window(movie: Movie, len: usize, live: impl Fn() -> bool) -> R<Window> {
    let video = movie.video().ok_or(BAD)?;
    let Codec::H264 { nal_len, .. } = &video.codec else { return Err(CODEC); };
    let nal_width = *nal_len;
    // Neither an audio tail nor the segment duration proves an unknown final picture.
    if video.timescale == 0 || video.duration == 0 || !video.samples.last().is_some_and(|s| s.duration > 0)
        || !crate::local_playback::valid_video_index(video, len, &live) { return Err(BAD); }
    let video_ranges = video_ranges(video, len, nal_width, &live)?;
    let mut ranges = Vec::new();
    for t in &movie.tracks {
        bounded_grow(&mut ranges, t.samples.len(), mp4::MAX_SAMPLES)?;
        for s in &t.samples {
            if !live() || s.size == 0 || s.size > crate::local_codec::MAX_ACCESS_UNIT ||
                s.offset.checked_add(s.size).is_none_or(|e| e > len) { return Err(BAD); }
            ranges.push(PacketRange { source: s.offset, size: s.size, packed: 0 });
        }
    }
    ranges.sort_unstable_by_key(|r| r.source);
    if ranges.windows(2).any(|p| p[0].source + p[0].size > p[1].source) { return Err(BAD); }
    let mut complete = Vec::new();
    complete.try_reserve_exact(ranges.len()).map_err(|_| BAD)?;
    Ok(Window { movie, bytes: Vec::new(), ranges, video_ranges, nal_width,
        full: Some(PacketHashes { active: Default::default(), complete }) })
}

pub(super) fn verify_full<S: Read + Seek>(source: &mut S, len: usize, movie: Movie, proof: IndexProof,
    live: impl Fn() -> bool, verify: impl FnOnce(&mut dyn Read) -> bool) -> R<(Movie, PacketIndex)> {
    let window = full_window(movie, len, &live)?;
    let mut stream = VerifiedStream::new(source, len, proof, window, live)?;
    if !verify(&mut stream) { return Err(REVOKED); }
    let result = stream.finish_parts()?;
    let digests = result.full.ok_or(BAD)?.complete;
    if digests.len() != result.ranges.len() { return Err(BAD); }
    Ok((result.movie, PacketIndex { ranges: result.ranges, digests }))
}

fn pts_us(track: &Track, sample: &Sample) -> Option<i64> {
    let pts = sample.dts.checked_add(sample.cts)?.checked_sub(track.delay)?;
    if track.timescale == 0 { return None; }
    i64::try_from(i128::from(pts) * 1_000_000 / i128::from(track.timescale)).ok()
}

/// Keep only the previous seek key and packets inside the immutable selection.
/// Absolute PTS and original duration are retained, never reset to window zero.
pub(super) fn selection_window(mut movie: Movie, bounds: super::SelectionBounds,
    len: usize, live: impl Fn() -> bool) -> R<Window> {
    let video = movie.video().ok_or(BAD)?;
    if bounds.start_us < 0 || bounds.end_us <= bounds.start_us
        || i128::from(bounds.end_us) * i128::from(video.timescale) > i128::from(video.duration) * 1_000_000
        || !live() {
        return Err(BAD);
    }
    let Codec::H264 { nal_len, .. } = &video.codec else { return Err(CODEC); };
    let spans = crate::local_playback::presentation_spans(video, &live).ok_or(BAD)?;
    if !crate::local_playback::covered_selection(&spans,bounds) {
        return Err("No complete picture coverage of authorized selection");
    }
    let nal_width = *nal_len;
    let video_ranges = video_ranges(video, len, nal_width, &live)?;
    let mut ranges = Vec::new();
    let mut size = 0usize;
    for track in &mut movie.tracks {
        if !live() { return Err(REVOKED); }
        let mut start = None;
        let mut end = 0usize;
        let mut first_inside = None;
        for (i, sample) in track.samples.iter().enumerate() {
            let pts = pts_us(track, sample).ok_or(BAD)?;
            if pts < bounds.end_us { end = i + 1; }
            let intersects = if track.is_video() {
                // The actual preceding presentation may cover the selected
                // start even when its source PTS precedes that instant.
                // Keep only the predecessor seek key and the real bounded
                // packet window; decoder independently proves each output.
                spans.binary_search_by_key(&pts, |s| s.0).ok().is_some_and(|j|
                    pts >= 0 && pts < bounds.end_us && spans[j].1 > bounds.start_us)
            } else { pts >= bounds.start_us && pts < bounds.end_us };
            if intersects { first_inside.get_or_insert(i); }
            if pts <= bounds.start_us && (track.is_audio() || sample.key) { start = Some(i); }
        }
        let start = match (track.is_video(), first_inside, start) {
            (true, None, _) => return Err("No picture inside authorized selection"),
            (true, Some(i), prior) => prior.or_else(|| track.samples[..=i].iter().rposition(|s| s.key)).ok_or(BAD)?,
            // A preceding AAC packet may straddle the selection start. The
            // existing PCM clip gate independently checks its actual samples.
            (false, Some(_), Some(i)) if i < end => i,
            (false, None, Some(i)) if i < end && pts_us(track, &track.samples[i])
                .is_some_and(|pts| i128::from(pts) + i128::from(track.samples[i].duration) * 1_000_000
                    / i128::from(track.timescale) > i128::from(bounds.start_us)) => i,
            (false, Some(i), _) => i,
            (false, None, _) => { track.samples.clear(); continue; }
        };
        if start >= end { return Err(BAD); }
        track.samples.truncate(end);
        track.samples.drain(..start);
        for sample in &mut track.samples {
            if !live() { return Err(REVOKED); }
            if sample.size == 0 || sample.size > crate::local_codec::MAX_ACCESS_UNIT
                || sample.offset.checked_add(sample.size).is_none_or(|n| n > len) {
                return Err(BAD);
            }
            let packed = size;
            size = size.checked_add(sample.size).filter(|n| *n <= MAX_WINDOW_BYTES)
                .ok_or("Local Matroska selection exceeds bounded decode window")?;
            bounded_grow(&mut ranges, 1, mp4::MAX_SAMPLES)?;
            ranges.push(PacketRange { source: sample.offset, size: sample.size, packed });
            sample.offset = packed;
        }
    }
    movie.tracks.retain(|t| !t.samples.is_empty());
    if movie.video().is_none() || size == 0 { return Err(BAD); }
    ranges.sort_unstable_by_key(|r| r.source);
    if ranges.windows(2).any(|pair| pair[0].source + pair[0].size > pair[1].source) { return Err(BAD); }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|_| "Local Matroska allocation failed")?;
    bytes.resize(size, 0);
    Ok(Window { movie, bytes, ranges, video_ranges, nal_width, full: None })
}

/// A forward-only Read of the pinned descriptor. The caller's existing full
/// digest consumes this stream; each index proof byte is compared against the
/// same data and only the selected payload bytes are copied. No later file read
/// can change the immutable decoder buffer.
pub(super) struct VerifiedStream<'a, S, F> {
    source: &'a mut S,
    len: usize,
    pos: usize,
    proof: IndexProof,
    proof_at: usize,
    packet_at: usize,
    video_at: usize,
    nal: NalCheck,
    window: Window,
    live: F,
    failed: bool,
}
impl<'a, S: Read + Seek, F: Fn() -> bool> VerifiedStream<'a, S, F> {
    pub(super) fn new(source: &'a mut S, len: usize, proof: IndexProof, window: Window, live: F) -> R<Self> {
        source.seek(SeekFrom::Start(0)).map_err(|_| BAD)?;
        Ok(Self { source, len, pos: 0, proof, proof_at: 0, packet_at: 0,
            video_at: 0, nal: NalCheck::default(), window, live, failed: false })
    }
    pub(super) fn finish(self) -> R<(Movie, Vec<u8>)> {
        let window = self.finish_parts()?;
        Ok((window.movie, window.bytes))
    }
    fn finish_parts(self) -> R<Window> {
        if self.failed || self.pos != self.len || self.proof_at != self.proof.spans.len()
            || self.packet_at != self.window.ranges.len() || self.video_at != self.window.video_ranges.len()
            || !(self.live)() { return Err(REVOKED); }
        // EOF is checked on the same handle, not any path.
        let mut extra = [0u8; 1];
        if self.source.read(&mut extra).map_err(|_| BAD)? != 0 || !(self.live)() { return Err(BAD); }
        Ok(self.window)
    }
}
pub(super) fn verify_window<S: Read + Seek>(source: &mut S, len: usize, proof: IndexProof,
    window: Window, live: impl Fn() -> bool, verify: impl FnOnce(&mut dyn Read) -> bool)
    -> R<(Movie, Vec<u8>)> {
    let mut stream = VerifiedStream::new(source, len, proof, window, live)?;
    if !verify(&mut stream) { return Err("Recording source authorization changed"); }
    stream.finish()
}

impl<S: Read + Seek, F: Fn() -> bool> Read for VerifiedStream<'_, S, F> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        use std::io::{Error, ErrorKind};
        let attempt = (|| -> std::io::Result<usize> {
            if self.failed || !(self.live)() { return Err(Error::new(ErrorKind::PermissionDenied, REVOKED)); }
            if self.pos == self.len || out.is_empty() { return Ok(0); }
            let nmax = (self.len - self.pos).min(out.len()).min(INDEX_PAGE_BYTES);
            let n = self.source.read(&mut out[..nmax])?;
            if n == 0 { return Err(Error::new(ErrorKind::UnexpectedEof, BAD)); }
            let end = self.pos + n;
            for span in &self.proof.spans[self.proof_at..] {
                if span.offset >= end { break; }
                let start = span.offset.max(self.pos);
                let stop = (span.offset + span.len).min(end);
                if start < stop {
                    let a = span.begin + start - span.offset;
                    if out[start - self.pos..stop - self.pos] != self.proof.bytes[a..a + stop - start] {
                        return Err(Error::new(ErrorKind::InvalidData, "Recording index changed during verification"));
                    }
                }
            }
            while self.proof.spans.get(self.proof_at).is_some_and(|s| s.offset + s.len <= end) {
                self.proof_at += 1;
            }
            while let Some(packet) = self.window.video_ranges.get(self.video_at).copied() {
                if packet.source >= end { break; }
                let start = packet.source.max(self.pos);
                let stop = (packet.source + packet.size).min(end);
                if start < stop && !self.nal.observe(&out[start - self.pos..stop - self.pos], self.window.nal_width) {
                    return Err(Error::new(ErrorKind::InvalidData, "Malformed local H.264 access unit"));
                }
                if stop < packet.source + packet.size { break; }
                if !self.nal.complete() {
                    return Err(Error::new(ErrorKind::InvalidData, "Malformed local H.264 access unit"));
                }
                self.video_at += 1;
                self.nal = NalCheck::default();
            }
            for packet in &self.window.ranges[self.packet_at..] {
                if packet.source >= end { break; }
                let start = packet.source.max(self.pos);
                let stop = (packet.source + packet.size).min(end);
                if start < stop {
                    let slice = &out[start - self.pos..stop - self.pos];
                    if let Some(full) = &mut self.window.full {
                        use sha2::Digest;
                        full.active.update(slice);
                        if stop == packet.source + packet.size {
                            full.complete.push(std::mem::take(&mut full.active).finalize().into());
                        }
                    } else {
                        let a = packet.packed + start - packet.source;
                        self.window.bytes[a..a + slice.len()].copy_from_slice(slice);
                    }
                }
            }
            while self.window.ranges.get(self.packet_at).is_some_and(|p| p.source + p.size <= end) {
                self.packet_at += 1;
            }
            if !(self.live)() { return Err(Error::new(ErrorKind::PermissionDenied, REVOKED)); }
            self.pos = end;
            Ok(n)
        })();
        if attempt.is_err() { self.failed = true; }
        attempt
    }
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
        segment_duration_ms: Option<f64>,
        default_video_ns: Option<u64>,
        last_video_ms: Option<u64>,
        audio_tail_delta: Option<i16>,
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
                segment_duration_ms: Some(125.0),
                default_video_ns: Some(33_333_333),
                last_video_ms: Some(13),
                audio_tail_delta: None,
            }
        }
    }
    fn mk(c: Case<'_>) -> Vec<u8> {
        let mut buf = el(
            EBML,
            &[u(0x42f7, 1), el(0x4282, b"matroska"), u(0x4285, 2)].concat(),
        );
        let mut info_body = u(0x2ad7b1, 1_000_000);
        if let Some(duration) = c.segment_duration_ms {
            info_body.extend(el(0x4489, &duration.to_be_bytes()));
        }
        let info = el(INFO, &info_body);
        let mut vt = [
            u(0xd7, 1),
            u(0x73c5, 1),
            u(0x83, 1),
            el(0x86, c.codec),
            el(0x63a2, &avcc()),
        ]
        .concat();
        if let Some(duration) = c.default_video_ns {
            vt.extend(u(0x23e383, duration));
        }
        vt.extend(el(0xe0, &[u(0xb0, 16), u(0xba, 16)].concat()));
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
        let mut second = u(0xe7, 128);
        if let Some(duration) = c.last_video_ms {
            second.extend(el(
                0xa0,
                &[el(0xa1, &payload(1, -16, 0, &gray(160))), u(0x9b, duration)].concat(),
            ));
        } else {
            second.extend(el(0xa3, &payload(1, -16, 0x80, &gray(160))));
        }
        if let (Some((_, aud)), Some(delta)) = (c.audio, c.audio_tail_delta) {
            second.extend(el(0xa3, &payload(2, delta, 0x80, aud)));
        }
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

    // Synthetic sparse logical source. The Void payload is represented by
    // zeros, not allocated or opened from any disk/recording/account.
    struct SparseRecording {
        prefix: Vec<u8>,
        gap: u64,
        suffix: Vec<u8>,
        pos: u64,
    }
    impl SparseRecording {
        fn len(&self) -> u64 { self.prefix.len() as u64 + self.gap + self.suffix.len() as u64 }
    }
    impl Read for SparseRecording {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let count = self.len().saturating_sub(self.pos).min(out.len() as u64) as usize;
            out[..count].fill(0);
            let end = self.pos + count as u64;
            for (at, bytes) in [(0, self.prefix.as_slice()), (self.prefix.len() as u64 + self.gap, self.suffix.as_slice())] {
                let start = at.max(self.pos);
                let stop = (at + bytes.len() as u64).min(end);
                if start < stop {
                    out[(start - self.pos) as usize..(stop - self.pos) as usize]
                        .copy_from_slice(&bytes[(start - at) as usize..(stop - at) as usize]);
                }
            }
            self.pos = end;
            Ok(count)
        }
    }
    impl Seek for SparseRecording {
        fn seek(&mut self, seek: SeekFrom) -> std::io::Result<u64> {
            let n = match seek {
                SeekFrom::Start(pos) => i128::from(pos),
                SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
                SeekFrom::End(delta) => i128::from(self.len()) + i128::from(delta),
            };
            self.pos = u64::try_from(n).map_err(|_| std::io::ErrorKind::InvalidInput)?;
            Ok(self.pos)
        }
    }

    fn m47p_short_fractional_clip(duration: u64, audio_tracks: u8) -> Vec<u8> {
        let header = el(
            EBML,
            &[u(0x42f7, 1), el(0x4282, b"matroska"), u(0x4285, 2)].concat(),
        );
        let info = el(INFO, &u(0x2ad7b1, 1_000_025));
        let mut ts = el(
            0xae,
            &[
                u(0xd7, 1),
                u(0x73c5, 1),
                u(0x83, 1),
                el(0x86, b"V_MPEG4/ISO/AVC"),
                el(0x63a2, &avcc()),
                el(0xe0, &[u(0xb0, 16), u(0xba, 16)].concat()),
            ]
            .concat(),
        );
        let mut cluster = u(0xe7, 0);
        let picture = |delta, length, luma| {
            el(
                0xa0,
                &[
                    el(0xa1, &payload(1, delta, 0, &gray(luma))),
                    u(0x9b, length),
                ]
                .concat(),
            )
        };
        cluster.extend(picture(0, 20, 126));
        for id in 2..2 + audio_tracks {
            ts.extend(el(
                0xae,
                &[
                    u(0xd7, u64::from(id)),
                    u(0x73c5, u64::from(id)),
                    u(0x83, 2),
                    el(0x86, b"A_AAC"),
                    el(0x63a2, &[0x11, 0x90]),
                    el(
                        0xe1,
                        &[el(0xb5, &48000.0f64.to_be_bytes()), u(0x9f, 2)].concat(),
                    ),
                ]
                .concat(),
            ));
            cluster.extend(el(0xa3, &payload(id, 0, 0x80, &silent_aac())));
        }
        cluster.extend(picture(20, duration, 80));
        cluster.extend(picture(40, 20, 160));
        [
            header,
            el(SEGMENT, &[info, el(TRACKS, &ts), el(CLUSTER, &cluster)].concat()),
        ]
        .concat()
    }

    #[test]
    fn m47p_fractional_block_end_keeps_contiguous_source_selection() {
        for audio_tracks in [0, 1] {
            let clip = m47p_short_fractional_clip(20, audio_tracks);
            let (descriptor, _) =
                descriptor_index(&mut std::io::Cursor::new(&clip), clip.len(), || true).unwrap();
            for movie in [parse(&clip, || true).unwrap(), descriptor] {
                let video = movie.video().unwrap();
                let (spans, tail) =
                    crate::local_playback::presentation_timeline(video, || true).unwrap();
                assert_eq!(movie.audio().is_some(), audio_tracks == 1);
                let selected = super::super::SelectionBounds {
                    start_us: 21_000,
                    end_us: 40_001,
                };
                let window = selection_window(movie, selected, clip.len(), || true)
                    .unwrap_or_else(|error| panic!("{error}; spans={spans:?}"));
                assert_eq!(spans, [(0, 20_000), (20_000, 40_001), (40_001, 60_001)]);
                assert_eq!(tail.unwrap().bound_target(1.0), 0.06);
                let retained = &window.movie.video().unwrap().samples;
                assert_eq!(retained.len(), 1);
                assert_eq!((retained[0].dts, retained[0].duration), (20_000, 20_001));
            }
        }
    }

    #[test]
    fn m47p_fractional_clock_does_not_hide_real_gap_or_select_extra_audio() {
        let clip = m47p_short_fractional_clip(19, 1);
        let (descriptor, _) =
            descriptor_index(&mut std::io::Cursor::new(&clip), clip.len(), || true).unwrap();
        for movie in [parse(&clip, || true).unwrap(), descriptor] {
            let spans =
                crate::local_playback::presentation_spans(movie.video().unwrap(), || true).unwrap();
            assert_eq!(spans[1], (20_000, 39_000));
            let crossing = super::super::SelectionBounds {
                start_us: 38_000,
                end_us: 40_001,
            };
            assert!(selection_window(movie, crossing, clip.len(), || true).is_err());
        }
        let multi = m47p_short_fractional_clip(20, 2);
        assert_eq!(parse(&multi, || true).err(), Some(CODEC));
        assert_eq!(
            descriptor_index(&mut std::io::Cursor::new(&multi), multi.len(), || true).err(),
            Some(CODEC)
        );
    }

    fn selection(start_ms: u64, end_ms: u64) -> super::super::SelectionBounds {
        super::super::SelectionBounds { start_us: (start_ms * 1_000) as i64, end_us: (end_ms * 1_000) as i64 }
    }
    fn sparse_fixture() -> SparseRecording {
        let file = mk(Case { unknown_segment: true, ..Case::default() });
        let at = file.windows(4).position(|b| b == CLUSTER.to_be_bytes()).unwrap();
        let gap = super::super::LOCAL_MAX_BYTES + 64 * 1024;
        let mut prefix = file[..at].to_vec();
        // Void EBML ID plus an eight-byte size, no materialized gap.
        prefix.push(0xec);
        prefix.extend_from_slice(&(gap | (1u64 << 56)).to_be_bytes());
        SparseRecording { prefix, gap, suffix: file[at..].to_vec(), pos: 0 }
    }

    #[test]
    fn w41_managed_recording_sparse_index_beyond_legacy_limit_captures_only_exact_window() {
        let mut source = sparse_fixture();
        let len = source.len() as usize;
        assert!(len as u64 > super::super::LOCAL_MAX_BYTES);
        let (index, proof) = descriptor_index(&mut source, len, || true).unwrap();
        assert_eq!(index.video().unwrap().duration, 125_000);
        assert!(index.video().unwrap().samples.iter().all(|s| s.offset as u64 > super::super::LOCAL_MAX_BYTES));
        assert!(proof.bytes.len() < 4096);
        let window = selection_window(index, selection(112, 125), len, || true).unwrap();
        assert_eq!(window.movie.video().unwrap().samples.len(), 1);
        assert_eq!(window.movie.video().unwrap().samples[0].dts, 112_000);
        assert!(window.bytes.len() < 4096);
        let mut stream = VerifiedStream::new(&mut source, len, proof, window, || true).unwrap();
        // Consume all synthetic bytes exactly as the original caller's streaming
        // digest does. No whole-file buffer or external file is created.
        assert_eq!(std::io::copy(&mut stream, &mut std::io::sink()).unwrap(), len as u64);
        let (movie, packet) = stream.finish().unwrap();
        let video = movie.video().unwrap();
        assert_eq!(video.duration, 125_000);
        assert_eq!(packet, gray(160));
        assert_eq!(video.samples[0].offset, 0);
        assert!(crate::local_playback::validate_access_units(video, &packet, || true));
    }

    #[test]
    fn w53_full_mkv_verified_descriptor_reads_only_current_packets_and_proved_tail() {
        use sha2::{Digest, Sha256};
        let mut source = sparse_fixture();
        let len = source.len() as usize;
        let mut expected = Sha256::new();
        assert_eq!(std::io::copy(&mut source, &mut expected).unwrap(), len as u64);
        let signed = expected.finalize();
        let (movie, proof) = descriptor_index(&mut source, len, || true).unwrap();
        let (movie, index) = verify_full(&mut source, len, movie, proof, || true, |fd| {
            let mut digest = Sha256::new();
            std::io::copy(fd, &mut digest).ok() == Some(len as u64) && digest.finalize() == signed
        }).unwrap();
        let t = movie.video().unwrap();
        let (spans, tail) = crate::local_playback::presentation_timeline(t, || true).unwrap();
        assert_eq!(spans.last().copied(), Some((112_000,125_000)));
        assert_eq!(tail.unwrap().bound_target(9.), 0.124999);
        assert!(index.digests.len() < 10 && len as u64 > super::super::LOCAL_MAX_BYTES);
        // Seek across three indexed windows, including the actual last frame,
        // then back to the first. No payload proportional to the file is kept.
        let mut scratch = Vec::new();
        for i in [0,2,1,2,0] {
            let sample = &t.samples[i];
            index.read(&mut source, sample, &mut scratch, &|| true).unwrap();
            assert_eq!(source.pos, (sample.offset + sample.size) as u64);
            assert_eq!(scratch.len(), sample.size);
            assert!(scratch.capacity() < 4096);
            if i == 2 { assert_eq!(scratch, gray(160)); }
        }
        assert!(index.read(&mut source,&t.samples[0],&mut scratch,&|| false).is_err());
        let chosen = &t.samples[2];
        let at = chosen.offset - source.prefix.len() - source.gap as usize;
        source.suffix[at] ^= 1; // same size and valid index; original byte identity still required
        assert!(index.read(&mut source, chosen, &mut scratch, &|| true).is_err());
        source.suffix.truncate(at + chosen.size - 1);
        assert!(index.read(&mut source, chosen, &mut scratch, &|| true).is_err());
    }

    #[test]
    fn w53_full_mkv_refuses_unproved_duration_and_partial_publication() {
        let audio = silent_aac();
        let bytes = mk(Case {audio:Some((&[0x11, 0x90], &audio)), default_video_ns:None,
            last_video_ms:None, ..Case::default()});
        let mut fd = std::io::Cursor::new(&bytes[..]);
        let (mov, proof) = descriptor_index(&mut fd, bytes.len(), || true).unwrap();
        assert!(verify_full(&mut fd, bytes.len(), mov, proof, || true, |_| true).is_err());
        let bytes = mk(Case::default()); let mut fd=std::io::Cursor::new(&bytes[..]);
        let (mov,proof)=descriptor_index(&mut fd,bytes.len(),||true).unwrap();
        assert!(verify_full(&mut fd,bytes.len(),mov,proof,||true,|reader| {
            reader.read(&mut [0; 1]).unwrap() == 1
        }).is_err());
    }

    #[test]
    fn w41_managed_recording_rejects_partial_stream_truncation_mutation_and_revoke() {
        let full = mk(Case::default());
        for mode in 0..4 {
            let mut source = std::io::Cursor::new(full.clone());
            let len = full.len();
            let (index, proof) = descriptor_index(&mut source, len, || true).unwrap();
            let window = selection_window(index, selection(37, 113), len, || true).unwrap();
            assert_eq!(window.movie.video().unwrap().samples.iter().map(|s| s.dts).collect::<Vec<_>>(),
                vec![0, 37_000, 112_000]);
            if mode == 1 { source.get_mut().truncate(len - 1); }
            if mode == 2 { source.get_mut()[0] ^= 1; } // real header mismatch during stream
            let alive = std::cell::Cell::new(true);
            let mut stream = VerifiedStream::new(&mut source, len, proof, window, || alive.get()).unwrap();
            if mode == 3 { alive.set(false); }
            if mode == 0 {
                assert_eq!(stream.read(&mut [0u8; 1]).unwrap(), 1);
            } else {
                assert!(std::io::copy(&mut stream, &mut std::io::sink()).is_err());
            }
            assert!(stream.finish().is_err());
        }
    }

    #[test]
    fn w41_managed_recording_checks_full_avc_shape_even_outside_window() {
        let full = mk(Case::default());
        let first = parse(&full, || true).unwrap().video().unwrap().samples[0];
        let mut source = std::io::Cursor::new(full.clone());
        // Make the malformed unselected sample before indexing: its index
        // proof thus matches exactly; only the full AVC shape gate rejects.
        source.get_mut()[first.offset..first.offset + 4].fill(0);
        let (index, proof) = descriptor_index(&mut source, full.len(), || true).unwrap();
        let win = selection_window(index, selection(112, 125), full.len(), || true).unwrap();
        let mut stream = VerifiedStream::new(&mut source, full.len(), proof, win, || true).unwrap();
        assert!(std::io::copy(&mut stream, &mut std::io::sink()).is_err());
        assert!(stream.finish().is_err());
        // A NAL prefix/body split across reads remains one complete access unit.
        let mut nal = NalCheck::default();
        for byte in [0, 0, 0, 2, 0x65, 1, 0, 0, 0, 1, 0x41] {
            assert!(nal.observe(&[byte], 4));
        }
        assert!(nal.complete());
        for malformed in [&[0, 0, 0, 0][..], &[0, 0, 0, 1, 0x80],
            &[0, 0, 0, 2, 0x65], &[0, 0, 0, 1, 0x65, 0]] {
            let mut nal = NalCheck::default();
            assert!(!nal.observe(malformed, 4) || !nal.complete());
        }
    }

    #[test]
    fn w41_managed_recording_caller_must_verify_complete_stream() {
        let full = mk(Case::default());
        for mode in 0..3 {
            let mut source = std::io::Cursor::new(full.clone());
            let (index, proof) = descriptor_index(&mut source, full.len(), || true).unwrap();
            let win = selection_window(index, selection(112, 125), full.len(), || true).unwrap();
            let result = verify_window(&mut source, full.len(), proof, win, || true, |stream| {
                if mode == 0 {
                    // A bad verifier that returns true without a full read
                    // cannot authorize even a structurally correct window.
                    return true;
                }
                let mut scratch = [0u8; 19];
                let mut pos = 0;
                loop {
                    let Ok(n) = stream.read(&mut scratch) else { return false; };
                    if n == 0 { break; }
                    if full.get(pos..pos + n) != Some(&scratch[..n]) { return false; }
                    pos += n;
                }
                // Synthetic byte-for-byte verifier instead of a crypto hash;
                // production passes its original SHA256/identity callback.
                mode == 2 && pos == full.len()
            });
            assert_eq!(result.is_ok(), mode == 2);
        }
    }

    #[test]
    fn w41_managed_recording_selection_keeps_preceding_key_not_outside_end() {
        let full = mk(Case::default());
        let mut source = std::io::Cursor::new(full.clone());
        let (index, proof) = descriptor_index(&mut source, full.len(), || true).unwrap();
        let win = selection_window(index, selection(37, 112), full.len(), || true).unwrap();
        assert_eq!(win.movie.video().unwrap().samples.iter().map(|s| s.dts).collect::<Vec<_>>(), vec![0, 37_000]);
        let mut stream = VerifiedStream::new(&mut source, full.len(), proof, win, || true).unwrap();
        let mut scratch = [0u8; 7]; // deliberately split header and samples
        let mut read = 0;
        loop {
            let n = stream.read(&mut scratch).unwrap();
            if n == 0 { break; }
            assert_eq!(&scratch[..n], &full[read..read+n]);
            read += n;
        }
        assert_eq!(read, full.len());
        let (movie, packets) = stream.finish().unwrap();
        let video = movie.video().unwrap();
        assert_eq!(video.duration, 125_000);
        assert_eq!(packets, [gray(126), gray(80)].concat());
        assert!(crate::local_playback::validate_access_units(video, &packets, || true));
        // Both endpoints lie inside the actual second picture's known
        // duration; its preceding source PTS is NOT a disallowed frame.
        let interior = selection_window(parse(&full, || true).unwrap(), selection(38, 111),
            full.len(), || true).unwrap();
        assert_eq!(interior.movie.video().unwrap().samples.iter().map(|s|s.dts).collect::<Vec<_>>(),
            vec![0,37_000]);
        assert!(selection_window(parse(&full, || true).unwrap(), selection(112, 126), full.len(), || true).is_err());
    }

    #[test]
    fn w52_av_unknown_last_picture_never_borrows_segment_or_audio_tail() {
        let audio = silent_aac();
        for segment_duration_ms in [Some(222.0), None] {
            let full = mk(Case {
                audio: Some((&[0x11, 0x90], &audio)),
                segment_duration_ms,
                default_video_ns: None,
                last_video_ms: None,
                audio_tail_delta: Some(72), // AAC PTS 200ms, end 221.333ms.
                ..Case::default()
            });
            let mut source = std::io::Cursor::new(&full);
            let (index, _proof) = descriptor_index(&mut source, full.len(), || true).unwrap();
            for movie in [parse(&full, || true).unwrap(), index] {
                let video = movie.video().unwrap();
                assert_eq!(video.duration, 112_000);
                assert_eq!(video.samples.last().unwrap().duration, 0);
                let audio = movie.audio().unwrap();
                assert_eq!(audio.duration, 221_333);
                let (spans, tail) =
                    crate::local_playback::presentation_timeline(video, || true).unwrap();
                assert_eq!(
                    spans,
                    vec![(0, 37_000), (37_000, 112_000), (112_000, 112_000)]
                );
                assert!(tail.is_none());
                // Prior PTS coverage is still usable, including exact end.
                assert!(crate::local_playback::covered_selection(&spans, selection(37, 112)));
                for invalid in [selection(111, 113), selection(112, 113), selection(200, 210)] {
                    assert!(!crate::local_playback::covered_selection(&spans, invalid));
                }
                let win = selection_window(movie, selection(37, 112), full.len(), || true).unwrap();
                assert_eq!(
                    win.movie.video().unwrap().samples.iter().map(|s| s.dts).collect::<Vec<_>>(),
                    vec![0, 37_000]
                );
            }
            for invalid in [selection(111, 113), selection(112, 113), selection(200, 210)] {
                assert!(selection_window(
                    parse(&full, || true).unwrap(), invalid, full.len(), || true
                ).is_err());
                let (index, _) = descriptor_index(&mut source, full.len(), || true).unwrap();
                assert!(selection_window(index, invalid, full.len(), || true).is_err());
            }
        }
    }

    #[test]
    fn w52_unknown_single_picture_in_av_has_no_positive_coverage() {
        let audio = silent_aac();
        let full = mk(Case {
            audio: Some((&[0x11, 0x90], &audio)),
            audio_tail_delta: Some(72),
            ..Case::default()
        });
        // Isolate finish's degenerate terminal evidence: the only picture
        // has PTS zero and no duration; the audio track still has valid data.
        let streams = parse(&full, || true).unwrap().tracks.into_iter().map(|mut track| {
            let default_us = if track.is_video() {
                track.samples.truncate(1);
                track.samples[0].duration = 0;
                None
            } else {
                Some(21_333)
            };
            Stream { track, default_us }
        }).collect();
        assert!(finish(streams, &Info { scale_ns: 1_000_000, end_us: Some(222_000) }).is_err());
    }

    #[test]
    fn w52_terminal_block_default_and_video_only_keep_proven_picture_coverage() {
        let audio = silent_aac();
        for (audio_track, default_video_ns, last_video_ms, segment_duration_ms, end_us) in [
            (true, Some(33_333_333), Some(13), Some(222.0), 125_000),
            (true, None, Some(13), Some(222.0), 125_000),
            (true, Some(33_333_333), None, Some(222.0), 145_333),
            (false, None, None, Some(125.0), 125_000),
        ] {
            let full = mk(Case {
                audio: audio_track.then_some((&[0x11, 0x90][..], audio.as_slice())),
                default_video_ns,
                last_video_ms,
                segment_duration_ms,
                audio_tail_delta: audio_track.then_some(72),
                ..Case::default()
            });
            let mut source = std::io::Cursor::new(&full);
            for beyond in [false, true] {
                let bounds = super::super::SelectionBounds {
                    start_us: 112_000,
                    end_us: end_us + if beyond { 1 } else { 0 },
                };
                let (index, _) = descriptor_index(&mut source, full.len(), || true).unwrap();
                for movie in [parse(&full, || true).unwrap(), index] {
                    let video = movie.video().unwrap();
                    assert_eq!(video.duration, end_us as u64);
                    assert_eq!(video.samples.last().unwrap().duration, (end_us - 112_000) as u32);
                    let (spans, tail) =
                        crate::local_playback::presentation_timeline(video, || true).unwrap();
                    assert_eq!(spans.last().copied(), Some((112_000, end_us)));
                    assert!(tail.is_some());
                    let result = selection_window(movie, bounds, full.len(), || true);
                    if beyond {
                        assert!(result.is_err());
                    } else {
                        let win = result.unwrap();
                        assert_eq!(win.movie.video().unwrap().samples.len(), 1);
                        assert_eq!(win.movie.video().unwrap().samples[0].dts, 112_000);
                    }
                }
            }
        }
    }

    #[test]
    fn w52_m16f_finish_preserves_terminal_classification_in_either_track_order() {
        let audio = silent_aac();
        let full = mk(Case {
            audio: Some((&[0x11, 0x90], &audio)),
            audio_tail_delta: Some(72),
            ..Case::default()
        });
        // Isolate the two finish branches from the ordinary AAC parser,
        // which supplies a known access-unit duration.
        for reverse in [false, true] {
            for audio_proven in [false, true] {
                let mut streams: Vec<_> = parse(&full, || true).unwrap().tracks.into_iter()
                    .map(|mut track| {
                        let default_us = (!track.is_video() && audio_proven).then_some(21_333);
                        track.samples.last_mut().unwrap().duration = 0;
                        Stream { track, default_us }
                    }).collect();
                if reverse { streams.reverse(); }
                let result = finish(streams, &Info { scale_ns: 1_000_000, end_us: Some(222_000) });
                if audio_proven {
                    let movie = result.unwrap();
                    let video = movie.video().unwrap();
                    let audio = movie.audio().unwrap();
                    assert_eq!(video.duration, 112_000);
                    assert_eq!(video.samples.last().unwrap().duration, 0);
                    assert_eq!(audio.duration, 221_333);
                    assert_eq!(audio.samples.last().unwrap().duration, 21_333);
                } else {
                    assert_eq!(result.unwrap_err(), "Local Matroska has no terminal packet duration");
                }
            }
        }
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
        let mut source = SliceIndex(&b);
        let mut r = Reader {
            data: &mut source,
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
        let mut fd=std::io::Cursor::new(&file[..]);
        let (index,proof)=descriptor_index(&mut fd,file.len(),||true).unwrap();
        let (full,verified)=verify_full(&mut fd,file.len(),index,proof,||true,|reader|{
            use sha2::{Digest,Sha256};
            let mut digest=Sha256::new();
            std::io::copy(reader,&mut digest).ok()==Some(file.len() as u64)
                && digest.finalize()==Sha256::digest(&file)
        }).unwrap();
        let mut scratch=Vec::new();
        for (managed,movie) in [(false,&movie),(true,&full)] {
            for track in &movie.tracks {
                let s = if track.is_video() {
                    &track.samples[2]
                } else {
                    &track.samples[0]
                };
                let raw = if managed {
                    verified.read(&mut fd,s,&mut scratch,&|| true).unwrap();
                    assert_eq!(scratch,&file[s.offset..s.offset+s.size]);
                    &scratch[..]
                } else { &file[s.offset..s.offset+s.size] };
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
}
