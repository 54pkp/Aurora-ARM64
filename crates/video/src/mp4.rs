//! A small ISO-BMFF (MP4) reader: just enough for H.264 + AAC in plain MP4
//! files (Steam's microtrailers) and fragmented MP4 segments (Steam's HLS and
//! DASH trailers).

/// Maximum video width or height (pixels) accepted from untrusted MP4 headers.
pub(crate) const MAX_DIM: u32 = 4096;
/// Maximum sample count accepted in MP4 sample tables (`stsz`/`stts`/`ctts`/`trun`, etc.).
pub(crate) const MAX_SAMPLES: usize = 500_000;
/// Cap on initial `Vec::with_capacity` preallocations from untrusted box counts.
const MAX_PREALLOC: usize = 16_384;

#[derive(Debug, Clone, PartialEq)]
pub enum Codec {
    H264 { nal_len: usize, sps: Vec<Vec<u8>>, pps: Vec<Vec<u8>> },
    Aac { config: Vec<u8>, channels: u16, rate: u32 },
    Other([u8; 4]),
}

#[derive(Debug, Clone)]
pub struct Track {
    pub id: u32,
    pub timescale: u32,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// Media time where presentation starts (edit list), in track units.
    pub delay: i64,
    /// Duration from the media header, in track units (0 for fragmented files).
    pub duration: u64,
    /// Sample table of a plain MP4; empty for fragmented files.
    pub samples: Vec<Sample>,
    default_duration: u32,
    default_size: u32,
    default_flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// Byte range in the file / segment.
    pub offset: usize,
    pub size: usize,
    /// Decode time, in track units.
    pub dts: i64,
    /// Composition offset, in track units.
    pub cts: i64,
    pub duration: u32,
    pub key: bool,
}

impl Track {
    /// Internal non-fragmented track for an already authorized local byte image.
    /// Fragment defaults stay private; neither network nor ISO-BMFF parsing uses this.
    pub(crate) fn local_index(id: u32, timescale: u32, codec: Codec, width: u32, height: u32) -> Option<Self> {
        if id == 0 || timescale == 0 { return None; }
        match &codec {
            Codec::H264 { .. } if (1..=MAX_DIM).contains(&width) && (1..=MAX_DIM).contains(&height) => {}
            Codec::Aac { .. } if width == 0 && height == 0 => {}
            _ => return None,
        }
        Some(Self { id, timescale, codec, width, height, delay: 0, duration: 0, samples: Vec::new(),
            default_duration: 0, default_size: 0, default_flags: 0 })
    }
    pub fn is_video(&self) -> bool {
        matches!(self.codec, Codec::H264 { .. })
    }
    pub fn is_audio(&self) -> bool {
        matches!(self.codec, Codec::Aac { .. })
    }
    /// Presentation time of a sample in seconds.
    pub fn pts(&self, s: &Sample) -> f64 {
        (s.dts + s.cts - self.delay) as f64 / self.timescale.max(1) as f64
    }
    pub fn seconds(&self, units: i64) -> f64 {
        units as f64 / self.timescale.max(1) as f64
    }
}

#[derive(Debug, Clone, Default)]
pub struct Movie {
    pub tracks: Vec<Track>,
}

impl Movie {
    pub fn video(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.is_video())
    }
    pub fn audio(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.is_audio())
    }
}

/// Big-endian reader over a byte slice that never panics.
#[derive(Clone, Copy)]
struct R<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> R<'a> {
    fn new(d: &'a [u8]) -> Self {
        Self { d, p: 0 }
    }
    fn left(&self) -> usize {
        self.d.len().saturating_sub(self.p)
    }
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.d.get(self.p..self.p.checked_add(n)?)?;
        self.p += n;
        Some(s)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        self.bytes(n).map(|_| ())
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.bytes(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.bytes(8)?.try_into().ok()?))
    }
    /// Version-dependent 32/64-bit field.
    fn uv(&mut self, v: u8) -> Option<u64> {
        if v == 1 { self.u64() } else { self.u32().map(u64::from) }
    }
}

/// Iterate the boxes in `d`: (type, payload, absolute offset of the box start).
fn boxes(d: &[u8], base: usize) -> impl Iterator<Item = ([u8; 4], &[u8], usize)> {
    let mut p = 0usize;
    std::iter::from_fn(move || {
        let mut r = R::new(d.get(p..)?);
        let size = r.u32()? as u64;
        let kind: [u8; 4] = r.bytes(4)?.try_into().ok()?;
        let (size, header) = match size {
            1 => (r.u64()?, 16u64),
            0 => ((d.len() - p) as u64, 8),
            s => (s, 8),
        };
        if size < header {
            return None;
        }
        // A box cut short (a partial download) still yields what is there.
        let end = (p as u64).checked_add(size).unwrap_or(d.len() as u64).min(d.len() as u64) as usize;
        let payload = d.get(p.checked_add(header as usize)?..end)?;
        let at = base.saturating_add(p);
        p = end;
        Some((kind, payload, at))
    })
}

fn child<'a>(d: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(d, 0).find(|(k, _, _)| k == kind).map(|(_, p, _)| p)
}

/// Parse the `moov` of an init segment or a whole MP4 file.
pub fn parse_movie(data: &[u8]) -> Result<Movie, String> {
    let moov = child(data, b"moov").ok_or("no moov box")?;
    let movie_scale = child(moov, b"mvhd")
        .and_then(|m| {
            let mut r = R::new(m);
            let v = r.u8()?;
            r.skip(3)?;
            r.uv(v)?;
            r.uv(v)?;
            r.u32()
        })
        .unwrap_or(1000);
    let trex: Vec<(u32, u32, u32, u32)> = child(moov, b"mvex")
        .map(|mvex| {
            boxes(mvex, 0)
                .filter(|(k, _, _)| k == b"trex")
                .filter_map(|(_, p, _)| {
                    let mut r = R::new(p);
                    r.skip(4)?;
                    let id = r.u32()?;
                    r.skip(4)?;
                    Some((id, r.u32()?, r.u32()?, r.u32()?))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut tracks = Vec::new();
    for (k, trak, _) in boxes(moov, 0) {
        if &k != b"trak" {
            continue;
        }
        if let Some(mut t) = parse_trak(trak, movie_scale) {
            if let Some(&(_, dur, size, flags)) = trex.iter().find(|x| x.0 == t.id) {
                t.default_duration = dur;
                t.default_size = size;
                t.default_flags = flags;
            }
            tracks.push(t);
        }
    }
    Ok(Movie { tracks })
}

fn parse_trak(trak: &[u8], movie_scale: u32) -> Option<Track> {
    let tkhd = child(trak, b"tkhd")?;
    let id = {
        let mut r = R::new(tkhd);
        let v = r.u8()?;
        r.skip(3)?;
        r.uv(v)?;
        r.uv(v)?;
        r.u32()?
    };
    let mdia = child(trak, b"mdia")?;
    let (timescale, duration) = {
        let mut r = R::new(child(mdia, b"mdhd")?);
        let v = r.u8()?;
        r.skip(3)?;
        r.uv(v)?;
        r.uv(v)?;
        (r.u32()?, r.uv(v)?)
    };
    let stbl = child(child(mdia, b"minf")?, b"stbl")?;
    let (codec, width, height) = parse_stsd(child(stbl, b"stsd")?)?;
    let delay = child(trak, b"edts").and_then(|e| child(e, b"elst")).and_then(|e| parse_elst(e, movie_scale, timescale)).unwrap_or(0);
    let samples = parse_stbl(stbl).unwrap_or_default();
    Some(Track { id, timescale, codec, width, height, delay, duration: if duration == u64::MAX { 0 } else { duration }, samples, default_duration: 0, default_size: 0, default_flags: 0 })
}

/// Start of presentation in media units: the first real edit's media time,
/// minus any leading empty edit (a delay).
fn parse_elst(e: &[u8], movie_scale: u32, timescale: u32) -> Option<i64> {
    let mut r = R::new(e);
    let v = r.u8()?;
    r.skip(3)?;
    let n = r.u32()? as usize;
    let entry_bytes = if v == 1 { 20 } else { 12 };
    if n > MAX_SAMPLES || r.left() < n.saturating_mul(entry_bytes) {
        return None;
    }
    let mut empty = 0i64;
    for _ in 0..n {
        let (dur, media) = if v == 1 { (r.u64()? as i64, r.u64()? as i64) } else { (r.u32()? as i64, r.u32()? as i32 as i64) };
        r.skip(4)?;
        if media == -1 {
            let scaled = dur.checked_mul(timescale as i64)? / movie_scale.max(1) as i64;
            empty = empty.checked_add(scaled)?;
        } else {
            return media.checked_sub(empty);
        }
    }
    None
}

fn parse_stsd(stsd: &[u8]) -> Option<(Codec, u32, u32)> {
    let mut r = R::new(stsd);
    r.skip(8)?; // version/flags, entry count
    let (kind, entry, _) = boxes(&stsd[r.p..], 0).next()?;
    match &kind {
        b"avc1" | b"avc3" => {
            let mut e = R::new(entry);
            e.skip(6 + 2 + 16)?;
            let w = e.u16()? as u32;
            let h = e.u16()? as u32;
            if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
                return None;
            }
            e.skip(4 + 4 + 4 + 2 + 32 + 2 + 2)?;
            let avcc = child(&entry[e.p..], b"avcC")?;
            Some((parse_avcc(avcc)?, w, h))
        }
        b"mp4a" => {
            let mut e = R::new(entry);
            e.skip(6 + 2 + 8)?;
            let channels = e.u16()?;
            e.skip(2 + 2 + 2)?;
            let rate = e.u32()? >> 16;
            let esds = child(&entry[e.p..], b"esds")?;
            let config = parse_esds(esds).unwrap_or_default();
            Some((Codec::Aac { config, channels, rate }, 0, 0))
        }
        other => Some((Codec::Other(*other), 0, 0)),
    }
}

pub(crate) fn parse_avcc(d: &[u8]) -> Option<Codec> {
    let mut r = R::new(d);
    r.skip(4)?;
    let nal_len = (r.u8()? & 3) as usize + 1;
    let n_sps = r.u8()? & 0x1f;
    let mut sps = Vec::new();
    for _ in 0..n_sps {
        let n = r.u16()? as usize;
        sps.push(r.bytes(n)?.to_vec());
    }
    let n_pps = r.u8()?;
    let mut pps = Vec::new();
    for _ in 0..n_pps {
        let n = r.u16()? as usize;
        pps.push(r.bytes(n)?.to_vec());
    }
    Some(Codec::H264 { nal_len, sps, pps })
}

/// The AudioSpecificConfig inside an `esds` box.
fn parse_esds(d: &[u8]) -> Option<Vec<u8>> {
    let mut r = R::new(d);
    r.skip(4)?;
    fn len(r: &mut R) -> Option<usize> {
        let mut n = 0usize;
        for _ in 0..4 {
            let b = r.u8()?;
            n = (n << 7) | (b & 0x7f) as usize;
            if b & 0x80 == 0 {
                break;
            }
        }
        Some(n)
    }
    while r.left() > 2 {
        let tag = r.u8()?;
        let n = len(&mut r)?;
        match tag {
            0x03 => {
                r.skip(2)?;
                let flags = r.u8()?;
                if flags & 0x80 != 0 {
                    r.skip(2)?;
                }
                if flags & 0x40 != 0 {
                    let l = r.u8()? as usize;
                    r.skip(l)?;
                }
                if flags & 0x20 != 0 {
                    r.skip(2)?;
                }
            }
            0x04 => r.skip(13)?,
            0x05 => return Some(r.bytes(n)?.to_vec()),
            _ => r.skip(n)?,
        }
    }
    None
}

/// The full sample table of a plain MP4 track.
fn parse_stbl(stbl: &[u8]) -> Option<Vec<Sample>> {
    let full = |k: &[u8; 4]| child(stbl, k).map(|b| (b.first().copied().unwrap_or(0), R::new(b.get(4..).unwrap_or_default())));
    // Sizes.
    let (_, mut r) = full(b"stsz")?;
    let fixed = r.u32()?;
    let count = r.u32()? as usize;
    if count == 0 || count > MAX_SAMPLES {
        return None;
    }
    if fixed == 0 && r.left() < count.saturating_mul(4) {
        return None;
    }
    let mut sizes = Vec::with_capacity(count.min(MAX_PREALLOC));
    for _ in 0..count {
        sizes.push(if fixed != 0 { fixed } else { r.u32()? });
    }
    // Chunk offsets.
    let offsets: Vec<u64> = if let Some((_, mut r)) = full(b"stco") {
        let n = r.u32()? as usize;
        if n > MAX_SAMPLES || r.left() < n.saturating_mul(4) {
            return None;
        }
        (0..n).map(|_| r.u32().map(u64::from)).collect::<Option<_>>()?
    } else {
        let (_, mut r) = full(b"co64")?;
        let n = r.u32()? as usize;
        if n > MAX_SAMPLES || r.left() < n.saturating_mul(8) {
            return None;
        }
        (0..n).map(|_| r.u64()).collect::<Option<_>>()?
    };
    // Samples per chunk.
    let (_, mut r) = full(b"stsc")?;
    let n = r.u32()? as usize;
    if n > MAX_SAMPLES || r.left() < n.saturating_mul(12) {
        return None;
    }
    let mut stsc = Vec::with_capacity(n.min(MAX_PREALLOC));
    for _ in 0..n {
        let first = r.u32()?;
        let per = r.u32()?;
        r.skip(4)?;
        stsc.push((first, per));
    }
    // Durations.
    let (_, mut r) = full(b"stts")?;
    let n = r.u32()? as usize;
    if n > MAX_SAMPLES || r.left() < n.saturating_mul(8) {
        return None;
    }
    let mut durs = Vec::with_capacity(count.min(MAX_PREALLOC));
    for _ in 0..n {
        let c = r.u32()? as usize;
        let d = r.u32()?;
        if durs.len().checked_add(c).is_none_or(|tot| tot > MAX_SAMPLES) {
            return None;
        }
        durs.extend(std::iter::repeat_n(d, c));
    }
    // Composition offsets.
    let mut ctts = Vec::new();
    if let Some((v, mut r)) = full(b"ctts") {
        let n = r.u32()? as usize;
        if n > MAX_SAMPLES || r.left() < n.saturating_mul(8) {
            return None;
        }
        for _ in 0..n {
            let c = r.u32()? as usize;
            let o = r.u32()?;
            if ctts.len().checked_add(c).is_none_or(|tot| tot > MAX_SAMPLES) {
                return None;
            }
            let o = if v == 1 { o as i32 as i64 } else { o as i64 };
            ctts.extend(std::iter::repeat_n(o, c));
        }
    }
    // Sync samples (1-based); none listed means every sample is a key frame.
    let sync: Option<Vec<u32>> = full(b"stss").and_then(|(_, mut r)| {
        let n = r.u32()? as usize;
        if n > MAX_SAMPLES || r.left() < n.saturating_mul(4) {
            return None;
        }
        (0..n).map(|_| r.u32()).collect()
    });

    let mut out = Vec::with_capacity(count.min(MAX_PREALLOC));
    let mut dts = 0i64;
    let mut idx = 0usize;
    for (ci, &off) in offsets.iter().enumerate() {
        let chunk = u32::try_from(ci).ok()?.checked_add(1)?;
        let per = stsc.iter().rev().find(|(f, _)| *f <= chunk).map(|x| x.1).unwrap_or(1);
        let mut pos = usize::try_from(off).ok()?;
        for _ in 0..per {
            if idx >= count {
                break;
            }
            let size = sizes[idx] as usize;
            let next_pos = pos.checked_add(size)?;
            let duration = durs.get(idx).copied().unwrap_or(0);
            let key = sync.as_ref().is_none_or(|s| s.binary_search(&(idx as u32 + 1)).is_ok());
            out.push(Sample { offset: pos, size, dts, cts: ctts.get(idx).copied().unwrap_or(0), duration, key });
            pos = next_pos;
            dts = dts.checked_add(duration as i64)?;
            idx += 1;
        }
    }
    Some(out)
}

/// The samples of one track inside a fragmented MP4 segment (`moof` + `mdat`
/// pairs). Offsets point into `data`.
pub fn parse_fragment(data: &[u8], track: &Track) -> Vec<Sample> {
    let mut out = Vec::new();
    for (k, moof, moof_at) in boxes(data, 0) {
        if &k != b"moof" {
            continue;
        }
        for (k, traf, _) in boxes(moof, 0) {
            if &k == b"traf" {
                parse_traf(traf, moof_at, track, &mut out);
            }
        }
    }
    out
}

fn parse_traf(traf: &[u8], moof_at: usize, t: &Track, out: &mut Vec<Sample>) -> Option<()> {
    let mut r = R::new(child(traf, b"tfhd")?);
    let flags = r.u32()? & 0xff_ffff;
    if r.u32()? != t.id {
        return None;
    }
    let mut base = moof_at as u64;
    if flags & 0x1 != 0 {
        base = r.u64()?;
    }
    if flags & 0x2 != 0 {
        r.skip(4)?;
    }
    let def_dur = if flags & 0x8 != 0 { r.u32()? } else { t.default_duration };
    let def_size = if flags & 0x10 != 0 { r.u32()? } else { t.default_size };
    let def_flags = if flags & 0x20 != 0 { r.u32()? } else { t.default_flags };
    let mut dts = child(traf, b"tfdt")
        .and_then(|b| {
            let mut r = R::new(b);
            let v = r.u8()?;
            r.skip(3)?;
            r.uv(v)
        })
        .unwrap_or(0) as i64;
    for (k, trun, _) in boxes(traf, 0) {
        if &k != b"trun" {
            continue;
        }
        let mut r = R::new(trun);
        let v = r.u8()?;
        let f = {
            let b = r.bytes(3)?;
            (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32
        };
        let n = r.u32()? as usize;
        if n > MAX_SAMPLES || out.len().checked_add(n).is_none_or(|tot| tot > MAX_SAMPLES) {
            return None;
        }
        let per_sample = ((f & 0x100 != 0) as usize + (f & 0x200 != 0) as usize + (f & 0x400 != 0) as usize + (f & 0x800 != 0) as usize) * 4;
        let header_extra: usize = if f & 0x1 != 0 { 4 } else { 0 } + if f & 0x4 != 0 { 4 } else { 0 };
        if r.left() < header_extra.saturating_add(n.saturating_mul(per_sample)) {
            return None;
        }
        let mut pos = i64::try_from(base).ok()?;
        if f & 0x1 != 0 {
            pos = pos.checked_add(r.u32()? as i32 as i64)?;
        }
        let first_flags = if f & 0x4 != 0 { Some(r.u32()?) } else { None };
        for i in 0..n {
            let duration = if f & 0x100 != 0 { r.u32()? } else { def_dur };
            let size = if f & 0x200 != 0 { r.u32()? } else { def_size };
            let sflags = if f & 0x400 != 0 { r.u32()? } else if i == 0 { first_flags.unwrap_or(def_flags) } else { def_flags };
            let cts = if f & 0x800 != 0 {
                let c = r.u32()?;
                if v == 0 { c as i64 } else { c as i32 as i64 }
            } else {
                0
            };
            let offset = usize::try_from(pos.max(0)).ok()?;
            out.push(Sample { offset, size: size as usize, dts, cts, duration, key: sflags & 0x1_0000 == 0 });
            pos = pos.checked_add(size as i64)?;
            dts = dts.checked_add(duration as i64)?;
        }
    }
    Some(())
}

/// Length-prefixed NAL units (MP4) to an Annex B byte stream (start codes),
/// with the parameter sets in front of key frames.
pub fn annex_b(sample: &[u8], nal_len: usize, params: Option<(&[Vec<u8>], &[Vec<u8>])>, out: &mut Vec<u8>) {
    out.clear();
    if let Some((sps, pps)) = params {
        for p in sps.iter().chain(pps) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(p);
        }
    }
    if !(1..=4).contains(&nal_len) {
        return;
    }
    let mut p = 0usize;
    while p.checked_add(nal_len).is_some_and(|e| e <= sample.len()) {
        let mut n = 0usize;
        for b in &sample[p..p + nal_len] {
            n = (n << 8) | *b as usize;
        }
        p += nal_len;
        let end = p.checked_add(n).unwrap_or(sample.len()).min(sample.len());
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&sample[p..end]);
        p = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn annex_b_rewrites_lengths() {
        let mut out = Vec::new();
        annex_b(&[0, 0, 0, 2, 0x65, 1, 0, 0, 0, 1, 0x41], 4, Some((&[vec![0x67]], &[vec![0x68]])), &mut out);
        assert_eq!(out, [0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 1, 0, 0, 0, 1, 0x41]);
    }

    #[test]
    fn fragment_samples() {
        // trun with duration, size, flags and signed composition offsets.
        let tfhd = bx(b"tfhd", &[&0x02_0000u32.to_be_bytes()[..], &1u32.to_be_bytes()].concat());
        let tfdt = bx(b"tfdt", &[&[1u8, 0, 0, 0][..], &3000u64.to_be_bytes()].concat());
        let mut trun = vec![1u8, 0, 0x0f, 0x01];
        trun.extend(2u32.to_be_bytes());
        trun.extend(0u32.to_be_bytes()); // data offset, patched below
        for (d, s, f, c) in [(1000u32, 5u32, 0u32, 2000i32), (1000, 3, 0x1_0000, -1000)] {
            trun.extend(d.to_be_bytes());
            trun.extend(s.to_be_bytes());
            trun.extend(f.to_be_bytes());
            trun.extend(c.to_be_bytes());
        }
        let trun_box = bx(b"trun", &trun);
        let traf = bx(b"traf", &[tfhd, tfdt, trun_box].concat());
        let moof_len = 8 + traf.len();
        let mut moof = bx(b"moof", &traf);
        // Data starts right after the moof's header + the mdat header.
        let data_off = (moof_len + 8) as u32;
        let pos = moof.windows(4).position(|w| w == b"trun").unwrap() + 4 + 8;
        moof[pos..pos + 4].copy_from_slice(&data_off.to_be_bytes());
        let mdat = bx(b"mdat", &[1, 2, 3, 4, 5, 6, 7, 8]);
        let data = [moof, mdat].concat();
        let t = Track { id: 1, timescale: 1000, codec: Codec::Other(*b"test"), width: 0, height: 0, delay: 1000, duration: 0, samples: vec![], default_duration: 0, default_size: 0, default_flags: 0 };
        let s = parse_fragment(&data, &t);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].offset, s[0].size, s[0].key), (data_off as usize, 5, true));
        assert_eq!((s[1].offset, s[1].size, s[1].key), (data_off as usize + 5, 3, false));
        assert_eq!(t.pts(&s[0]), 4.0);
        assert_eq!(t.pts(&s[1]), 2.0);
    }

    #[test]
    fn short_trim_keeps_fractional_picture_tail_and_separate_audio_clock() {
        fn words(data: &[u32]) -> Vec<u8> {
            data.iter().flat_map(|n| n.to_be_bytes()).collect()
        }

        // Essential plain-MP4 tables from two synthetic clips cut at 37ms
        // and on either side of the source keyframe at 266933us. The payload
        // is a stub: this test exercises the real demux timeline, not a codec.
        fn track(id: u32, scale: u32, durs: &[u32], edits: &[(u32, i32)], entry: Vec<u8>) -> Vec<u8> {
            let mdhd = bx(b"mdhd", &words(&[0, 0, 0, scale, durs.iter().sum()]));
            let table = [bx(b"stsd", &[words(&[0, 1]), entry].concat()),
                bx(b"stsz", &words(&[0, 1, durs.len() as u32])),
                bx(b"stco", &words(&[0, 1, 8 + (id - 1) * 16])),
                bx(b"stsc", &words(&[0, 1, 1, durs.len() as u32, 1])),
                bx(b"stts", &words(&[vec![0, durs.len() as u32],
                    durs.iter().flat_map(|&d| [1, d]).collect()].concat()))];
            let stbl = if id == 1 { [table.concat(), bx(b"stss", &words(&[0, 1, 1]))].concat() }
                else { table.concat() };
            let mut elst = words(&[0, edits.len() as u32]);
            for &(duration, media) in edits {
                elst.extend(words(&[duration, media as u32, 0x0001_0000]));
            }
            let mdia = bx(b"mdia", &[mdhd, bx(b"minf", &bx(b"stbl", &stbl))].concat());
            bx(b"trak", &[bx(b"tkhd", &words(&[0, 0, 0, id])),
                bx(b"edts", &bx(b"elst", &elst)), mdia].concat())
        }

        let mut avc1 = vec![0; 24];
        avc1.extend_from_slice(&64u16.to_be_bytes());
        avc1.extend_from_slice(&48u16.to_be_bytes());
        avc1.resize(78, 0);
        avc1.extend(bx(b"avcC", &[1, 0x64, 0, 0x1f, 0xff, 0xe0, 0]));
        let mut mp4a = vec![0; 28];
        mp4a[16..18].copy_from_slice(&2u16.to_be_bytes());
        mp4a[24..28].copy_from_slice(&(48_000u32 << 16).to_be_bytes());
        mp4a.extend(bx(b"esds", &[0, 0, 0, 0, 5, 2, 0x11, 0x90]));

        let cases: &[(u32, u32, &[u32], u32)] = &[
            (229_000, 196_567, &[29_733, 33_367, 33_367, 33_366, 33_367, 33_367, 32_433], 48),
            (231_000, 229_933, &[29_733, 33_367, 33_367, 33_366, 33_367, 33_367, 33_366, 1_067], 144),
        ];
        for &(clip_us, last_pts, video_durations, audio_terminal) in cases {
            let mut audio_durations = [1024; 9];
            audio_durations[8] = audio_terminal;
            let moov = bx(b"moov", &[
                bx(b"mvhd", &words(&[0, 0, 0, 6_000_000])),
                track(1, 1_000_000, video_durations, &[(clip_us * 6, 0)], bx(b"avc1", &avc1)),
                // The edit's 344000 movie ticks are exactly 2752 AAC ticks.
                // They place the first *coded* AAC packet, not proof of audible onset.
                track(2, 48_000, &audio_durations, &[(344_000, -1),
                    (audio_durations.iter().sum::<u32>() * 125, 0)], bx(b"mp4a", &mp4a)),
            ].concat());
            let movie = parse_movie(&[bx(b"mdat", &[0; 32]), moov].concat()).unwrap();
            let v = movie.video().unwrap();
            let a = movie.audio().unwrap();
            assert_eq!((v.timescale, a.timescale), (1_000_000, 48_000));
            assert_eq!(v.samples.len(), video_durations.len());
            assert_eq!(a.samples.len(), audio_durations.len());
            assert!(v.samples[0].key);
            let tail = v.samples.last().unwrap();
            assert!(!tail.key);
            assert_eq!(v.pts(&v.samples[0]), 0.0);
            assert!((v.pts(tail) * 1_000_000.0 - f64::from(last_pts)).abs() < 1e-6);
            assert_eq!(tail.duration, clip_us - last_pts);
            assert_eq!(v.duration, u64::from(clip_us));
            // An edit must not normalize the audio to zero or round it to
            // a whole video frame; keep the short last AAC duration too.
            assert!((a.pts(&a.samples[0]) * 48_000.0 - 2752.0).abs() < 1e-6);
            let tail = a.samples.last().unwrap();
            assert_eq!(tail.duration, audio_terminal);
            assert_eq!((tail.dts - a.delay + i64::from(tail.duration)) * 1_000_000,
                i64::from(clip_us) * i64::from(a.timescale));
        }
    }

    #[test]
    fn rejects_oversized_sample_tables_and_dimensions() {
        // Oversized avc1 dimensions (65535x65535) must be rejected.
        let mut avc1_body = vec![0u8; 6 + 2 + 16];
        avc1_body.extend_from_slice(&65535u16.to_be_bytes());
        avc1_body.extend_from_slice(&65535u16.to_be_bytes());
        avc1_body.extend_from_slice(&vec![0u8; 4 + 4 + 4 + 2 + 32 + 2 + 2]);
        avc1_body.extend_from_slice(&bx(b"avcC", &[1, 0x64, 0, 0x1f, 0xff, 0xe0, 0]));
        let mut stsd = vec![0u8; 8];
        stsd.extend_from_slice(&bx(b"avc1", &avc1_body));
        let stbl_bad_dim = bx(b"stbl", &bx(b"stsd", &stsd));
        let tkhd = bx(b"tkhd", &[&[0u8; 12][..], &1u32.to_be_bytes()].concat());
        let mdhd = bx(b"mdhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &1000u32.to_be_bytes()].concat());
        let mdia = bx(b"mdia", &[mdhd, bx(b"minf", &stbl_bad_dim)].concat());
        let moov = bx(b"moov", &bx(b"trak", &[tkhd.clone(), mdia].concat()));
        assert!(parse_movie(&moov).unwrap().video().is_none(), "65535x65535 track must be rejected");

        // Valid 320x180 track with > 500_000 fixed samples in stsz must fail sample table parsing.
        let mut avc1_ok = vec![0u8; 6 + 2 + 16];
        avc1_ok.extend_from_slice(&320u16.to_be_bytes());
        avc1_ok.extend_from_slice(&180u16.to_be_bytes());
        avc1_ok.extend_from_slice(&vec![0u8; 4 + 4 + 4 + 2 + 32 + 2 + 2]);
        avc1_ok.extend_from_slice(&bx(b"avcC", &[1, 0x64, 0, 0x1f, 0xff, 0xe0, 0]));
        let mut stsd_ok = vec![0u8; 8];
        stsd_ok.extend_from_slice(&bx(b"avc1", &avc1_ok));
        let mut stsz = vec![0u8; 4];
        stsz.extend_from_slice(&16u32.to_be_bytes()); // fixed size
        stsz.extend_from_slice(&500_001u32.to_be_bytes());
        let mut stco = vec![0u8; 4];
        stco.extend_from_slice(&1u32.to_be_bytes());
        stco.extend_from_slice(&0u32.to_be_bytes());
        let mut stsc = vec![0u8; 4];
        stsc.extend_from_slice(&1u32.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes());
        stsc.extend_from_slice(&500_001u32.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes());
        let mut stts = vec![0u8; 4];
        stts.extend_from_slice(&1u32.to_be_bytes());
        stts.extend_from_slice(&500_001u32.to_be_bytes());
        stts.extend_from_slice(&10u32.to_be_bytes());
        let stbl_big = bx(
            b"stbl",
            &[bx(b"stsd", &stsd_ok), bx(b"stsz", &stsz), bx(b"stco", &stco), bx(b"stsc", &stsc), bx(b"stts", &stts)].concat(),
        );
        let mdia_big = bx(b"mdia", &[bx(b"mdhd", &[&[0u8; 12][..], &1000u32.to_be_bytes(), &1000u32.to_be_bytes()].concat()), bx(b"minf", &stbl_big)].concat());
        let moov_big = bx(b"moov", &bx(b"trak", &[tkhd, mdia_big].concat()));
        let movie = parse_movie(&moov_big).unwrap();
        assert!(movie.video().unwrap().samples.is_empty(), "stsz > 500_000 samples must be rejected");

        // Fragment trun with > 500_000 samples must yield empty samples.
        let tfhd = bx(b"tfhd", &[&0u32.to_be_bytes()[..], &1u32.to_be_bytes()].concat());
        let mut trun = vec![0u8; 4];
        trun.extend_from_slice(&500_001u32.to_be_bytes());
        let moof = bx(b"moof", &bx(b"traf", &[tfhd, bx(b"trun", &trun)].concat()));
        let t = Track { id: 1, timescale: 1000, codec: Codec::Other(*b"test"), width: 0, height: 0, delay: 0, duration: 0, samples: vec![], default_duration: 1, default_size: 1, default_flags: 0 };
        assert!(parse_fragment(&moof, &t).is_empty(), "trun > 500_000 samples must be rejected");
    }
}
