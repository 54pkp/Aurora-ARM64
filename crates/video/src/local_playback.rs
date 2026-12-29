//! A codec-only local path. Packets come from an authorized memory buffer,
//! never a path, URL, executable or trailer backend.
use crate::mp4::{Codec, Track};

const MAX_ACCESS_UNIT: usize = 16 * 1024 * 1024;

/// Unlike the streaming trailer adapter, an authorized local file must not
/// silently truncate an access unit or accept unconsumed trailing bytes.
/// Check the complete payload before any platform decoder sees it.
fn complete_nals(sample: &[u8], len: usize) -> bool {
    if sample.is_empty() || sample.len() > MAX_ACCESS_UNIT || !(1..=4).contains(&len) {
        return false;
    }
    let mut remaining = sample;
    while !remaining.is_empty() {
        let Some(prefix) = remaining.get(..len) else { return false; };
        let nal = prefix.iter().fold(0u32, |v, b| (v << 8) | u32::from(*b)) as usize;
        let Some(end) = len.checked_add(nal) else { return false; };
        let Some(unit) = remaining.get(len..end) else { return false; };
        if unit.is_empty() || unit[0] & 0x80 != 0 || unit[0] & 0x1f == 0 {
            return false;
        }
        remaining = &remaining[end..];
    }
    true
}

/// Validate actual in-memory data, not merely the container's declared size.
/// The caller retains responsibility for verifying the publication digest.
pub(crate) fn validate_access_units(track: &Track, bytes: &[u8], live: impl Fn() -> bool) -> bool {
    let Codec::H264 { nal_len, sps, pps } = &track.codec else { return false; };
    if !(1..=4).contains(nal_len) || sps.is_empty() || pps.is_empty()
        || sps.len() > 32 || pps.len() > 256
        || !sps.iter().all(|p| p.first().is_some_and(|b| b & 0x9f == 7) && p.len() <= 65535)
        || !pps.iter().all(|p| p.first().is_some_and(|b| b & 0x9f == 8) && p.len() <= 65535)
        || !track.samples.first().is_some_and(|s| s.key)
    {
        return false;
    }
    let mut previous_dts = None;
    let mut previous_end = 0usize;
    for sample in &track.samples {
        // Reject aliased/overlapping physical ranges. The aggregate bytes
        // inspected are therefore bounded by the authorized file length.
        if !live() || sample.offset < previous_end || previous_dts.is_some_and(|dts| sample.dts < dts) {
            return false;
        }
        let Some(end) = sample.offset.checked_add(sample.size) else { return false; };
        let Some(data) = bytes.get(sample.offset..end) else { return false; };
        if !complete_nals(data, *nal_len) { return false; }
        previous_dts = Some(sample.dts);
        previous_end = end;
    }
    live()
}

#[cfg(test)]
mod tests {
    use super::{complete_nals, clipped_picture_span, covered_selection, presentation_spans};

    #[test]
    fn w52_picture_intervals_use_pts_not_decode_order_and_known_terminal_length() {
        use crate::mp4::{Track,Codec,Sample};
        let mut track=Track::local_index(1,1_000_000,
            Codec::H264 { nal_len:4,sps:vec![],pps:vec![] },16,16).unwrap();
        track.duration=125_000;
        let s=|dts,cts,duration|Sample{offset:0,size:1,dts,cts,duration,key:true};
        // Decode order differs from presentation order; durations are
        // clipped against the actual next presentation, not the next DTS.
        track.samples=vec![s(0,0,50_000),s(37_000,37_000,51_000),s(74_000,-37_000,37_000)];
        assert_eq!(presentation_spans(&track,||true),Some(vec![(0,37_000),(37_000,74_000),(74_000,125_000)]));
        assert!(presentation_spans(&track,||false).is_none());
        track.samples[1].duration=0;
        let spans=presentation_spans(&track,||true).unwrap();
        assert_eq!(spans.last().copied(),Some((74_000,74_000))); // no invented last frame
        assert!(!covered_selection(&spans,crate::native_file::SelectionBounds{start_us:75_000,end_us:76_000}));
        track.samples[2].cts=0;
        assert!(presentation_spans(&track,||true).is_none()); // ambiguous PTS
    }

    #[test]
    fn w52_first_tail_seek_uses_verified_pts_before_any_eos() {
        use crate::mp4::{Track, Codec, Sample};
        let mut track = Track::local_index(1, 1_000_000,
            Codec::H264 { nal_len: 4, sps: vec![], pps: vec![] }, 16, 16).unwrap();
        track.duration = 8_000_000;
        track.samples = vec![Sample {
            offset: 0, size: 1, dts: 0, cts: 7_240_000, duration: 10_000, key: true,
        }];
        let spans = presentation_spans(&track, || true).unwrap();
        let session = || crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        let sh = session();
        let mut st = sh.lock();
        st.duration = 8.0;
        st.target = st.ordinary_local_target(8.0).unwrap(); // raced table validation
        assert_eq!(clipped_picture_span(spans[0], (st.target * 1e6).round() as i64, None), None);
        super::install_seek_end(&mut st, &spans);
        assert_eq!(st.clock, st.target);
        assert_eq!((st.target * 1e6).round() as i64, 7_249_999);
        assert_eq!(st.ordinary_local_target(7.241), Some(7.241));
        assert_eq!(st.ordinary_local_target(0.0), Some(0.0));
        assert!(!st.video_eos && !st.has_frame && st.local_frame_end.is_none());
        assert_eq!(st.duration, 8.0);
        let target = (st.ordinary_local_target(7.9).unwrap() * 1e6).round() as i64;
        let presentation = clipped_picture_span(spans[0], target, None).unwrap();
        assert_eq!(presentation, (7_249_999, 7_250_000));
        drop(st);
        let frame = || crate::local_codec::VideoFrame {
            pts_us: Some(7_240_000), width: 1, height: 1, rgba: vec![255; 4],
        };
        super::picture(&sh, 0, presentation, frame()).unwrap();
        let mut st = sh.lock();
        assert_eq!(st.frames.len(), 1);
        assert_eq!(st.local_frame_end, Some(7.25));
        st.restart(0.0);
        assert!(st.local_frame_end.is_none() && st.frames.is_empty());
        assert_eq!((st.ordinary_local_target(8.0).unwrap() * 1e6).round() as i64, target);
        drop(st);
        sh.stop.store(true, std::sync::atomic::Ordering::Release);
        super::picture(&sh, 0, presentation, frame()).unwrap();
        assert!(sh.lock().frames.is_empty());

        // Same nominal duration, different verified image. An unknown
        // terminal length cannot borrow a previous image's seek bound.
        let replacement = session();
        let mut st = replacement.lock();
        st.duration = 8.0;
        assert_eq!(st.local_seek_end, None);
        super::install_seek_end(&mut st, &[(1_000, 2_000), (2_000, 2_000)]);
        assert_eq!(st.ordinary_local_target(7.9), Some(7.9));
        super::install_seek_end(&mut st, &[(42_000, 42_001)]);
        let tick = (st.ordinary_local_target(8.0).unwrap() * 1e6).round() as i64;
        assert_eq!(tick, 42_000);
    }

    #[test]
    fn w52_local_picture_overlap_is_exact_and_never_fills_source_gaps() {
        use crate::native_file::SelectionBounds;
        let b = SelectionBounds { start_us: 38_000, end_us: 111_000 };
        assert_eq!(clipped_picture_span((37_000,125_000),38_000,Some(b)),Some((38_000,111_000)));
        assert_eq!(clipped_picture_span((37_000,125_000),110_999,Some(b)),Some((110_999,111_000)));
        assert!(covered_selection(&[(0,37_000),(37_000,125_000)],b));
        assert!(!covered_selection(&[(37_000,70_000),(70_001,125_000)],b));
        assert!(!covered_selection(&[(37_000,110_999)],b));
        assert_eq!(clipped_picture_span((37_000,38_000),38_000,Some(b)),None);
        assert_eq!(clipped_picture_span((111_000,125_000),38_000,Some(b)),None);
        assert_eq!(clipped_picture_span((-1,125_000),38_000,Some(b)),None);
        assert_eq!(clipped_picture_span((37_000,125_000),50_000,None),Some((50_000,125_000)));
        assert_eq!(clipped_picture_span((37_000,125_000),125_000,None),None);
    }

    #[test]
    fn access_units_reject_malformed_lengths_and_headers() {
        assert!(complete_nals(&[0, 0, 0, 2, 0x65, 1, 0, 0, 0, 1, 0x41], 4));
        for data in [&[0, 0, 0, 2, 0x65][..], &[0, 0, 0, 0], &[0, 0, 0, 1, 0x80], &[0, 0, 0, 1, 0x65, 0]] {
            assert!(!complete_nals(data, 4));
        }
        assert!(!complete_nals(&[1, 0x65], 0));
        assert!(!complete_nals(&[], 4));
    }
}

use crate::{local_codec as codec, mp4, Shared};
use std::sync::Arc;
use std::time::Instant;

fn clock_us(ticks: i64, scale: u32) -> Option<i64> {
    if scale == 0 {return None;}
    i64::try_from(i128::from(ticks) * 1_000_000 / i128::from(scale)).ok()
}

fn times(sample: &mp4::Sample, delay: i64, scale: u32) -> Option<(i64, i64)> {
    let pts = sample.dts.checked_add(sample.cts)?.checked_sub(delay)?;
    let dts = sample.dts.checked_sub(delay)?;
    Some((clock_us(pts, scale)?, clock_us(dts, scale)?))
}

/// Container-backed display intervals on the identical integer-microsecond
/// clock used to submit local codec packets. The next PTS caps overlap;
/// a missing terminal duration cannot establish a picture's exclusive end.
/// This adds no packet/decoded-image allocation and remains under the
/// existing sample-table bound.
pub(crate) fn presentation_spans(track: &Track, live: impl Fn() -> bool) -> Option<Vec<(i64,i64)>> {
    if track.samples.is_empty() || track.samples.len() > mp4::MAX_SAMPLES { return None; }
    let movie_end = clock_us(i64::try_from(track.duration).ok()?, track.timescale)?;
    if movie_end <= 0 { return None; }
    let mut spans = Vec::new();
    spans.try_reserve_exact(track.samples.len()).ok()?;
    for sample in &track.samples {
        if !live() { return None; }
        let start_ticks = sample.dts.checked_add(sample.cts)?.checked_sub(track.delay)?;
        let pts = clock_us(start_ticks, track.timescale)?;
        let end = if sample.duration == 0 { i64::MIN }
            else { clock_us(start_ticks.checked_add(i64::from(sample.duration))?, track.timescale)? };
        spans.push((pts, end));
    }
    spans.sort_unstable_by_key(|s| s.0);
    for i in 0..spans.len() {
        if !live() { return None; }
        let (pts, declared) = spans[i];
        let next = spans.get(i+1).map(|s| s.0);
        if next.is_some_and(|next| next <= pts) { return None; }
        let end = match (declared, next) {
            (i64::MIN, Some(next)) => next,
            (i64::MIN, None) => pts, // no proof for a terminal duration
            (end, Some(next)) => end.min(next),
            (end, None) => end,
        }.min(movie_end);
        spans[i].1 = end;
    }
    live().then_some(spans)
}

fn clipped_picture_span(span: (i64,i64), target: i64,
    selection: Option<crate::native_file::SelectionBounds>) -> Option<(i64,i64)>
{
    let (source_pts, source_end) = span;
    // Preserve the prior negative preroll guard. The submitted coordinate
    // may be clipped to a real time already covered by this exact picture;
    // it is never a changed or invented source PTS.
    if source_pts < 0 || source_end <= source_pts { return None; }
    let lo = source_pts.max(target).max(selection.map_or(0, |b| b.start_us));
    let hi = source_end.min(selection.map_or(i64::MAX, |b| b.end_us));
    (lo < hi).then_some((lo,hi))
}

pub(crate) fn covered_selection(spans: &[(i64,i64)], bounds: crate::native_file::SelectionBounds) -> bool {
    if bounds.start_us < 0 || bounds.end_us <= bounds.start_us { return false; }
    let mut covered = bounds.start_us;
    for &span in spans {
        if let Some((lo,hi)) = clipped_picture_span(span, bounds.start_us, Some(bounds)) {
            if lo != covered { return false; }
            covered = hi;
            if covered == bounds.end_us { return true; }
        }
    }
    false
}

fn current(sh: &Shared, epoch: u64) -> bool {
    !sh.stopped() && sh.epoch() == epoch
}

fn sample_bytes<'a>(sample: &mp4::Sample, bytes: &'a [u8]) -> Option<&'a [u8]> {
    (sample.size != 0 && sample.size <= MAX_ACCESS_UNIT)
        .then(|| bytes.get(sample.offset..sample.offset.checked_add(sample.size)?))?
}

// Do not call the tolerant streaming converter on a private packet. A packet
// with many tiny NALs must not expand into an oversized codec allocation.
fn avc_packet(raw: &[u8], n: usize, headers: Option<(&[Vec<u8>], &[Vec<u8>])>, out: &mut Vec<u8>) -> bool {
    if !(1..=4).contains(&n) || raw.is_empty() || raw.len() > MAX_ACCESS_UNIT {return false;}
    out.clear();
    let mut add = |x: &[u8]| -> bool {
        if x.is_empty() || out.len().checked_add(4).and_then(|i|i.checked_add(x.len())).is_none_or(|end|end>MAX_ACCESS_UNIT) {
            return false;
        }
        out.extend_from_slice(&[0,0,0,1]); out.extend_from_slice(x); true
    };
    if let Some((s,p))=headers {
        for v in s.iter().chain(p) {if !add(v) {return false;}}
    }
    let mut tail=raw;
    while !tail.is_empty() {
        let Some(len)=tail.get(..n).map(|p|p.iter().fold(0usize,|v,b|(v<<8)|usize::from(*b))) else{return false;};
        let Some(end)=len.checked_add(n) else{return false;};
        let Some(unit)=tail.get(n..end) else{return false;};
        if !add(unit) {return false;}
        tail=&tail[end..];
    }
    true
}

fn seek_start(track: &Track, target: i64) -> usize {
    track.samples.iter().rposition(|s| (!track.is_video() || s.key)
        && times(s,track.delay,track.timescale).is_some_and(|(pts,_)|pts<=target)).unwrap_or(0)
}

fn run_epoch(
    sh: &Shared, epoch: u64, track: &Track, bytes: &[u8], target: i64,
    dec: &mut codec::Decoder, mut output: impl FnMut(codec::Frame) -> Result<bool, String>,
) -> Result<(), String> {
    let mut packet = Vec::new();
    let start = seek_start(track,target);
    for index in start..=track.samples.len() {
        if !current(sh,epoch) {return Ok(());}
        let item = match track.samples.get(index) {
            None => None,
            Some(sample) => {
                let (pts,dts)=times(sample,track.delay,track.timescale).ok_or("Invalid local packet timestamp")?;
                let raw = sample_bytes(sample,bytes).ok_or("Invalid local packet range")?;
                let au = match &track.codec {
                    Codec::H264{nal_len,sps,pps} => {
                        if !avc_packet(raw,*nal_len,(index==start || sample.key).then_some((sps,pps)),&mut packet) {
                            return Err("Invalid local H.264 access unit".into());
                        }
                        packet.as_slice()
                    }
                    Codec::Aac{..}=>raw,
                    _=>return Err("Unsupported local packet".into()),
                };
                Some((au,pts,dts))
            }
        };
        loop {
            if !current(sh,epoch) {return Ok(());}
            let sent=match item {
                Some((au,pts,dts))=>dec.submit(au,Some(pts),Some(dts)),
                None=>dec.finish(),
            }.map_err(|e|e.to_string())?;
            let mut drained=false;
            loop {
                if !current(sh,epoch) {return Ok(());}
                match dec.receive().map_err(|e|e.to_string())? {
                    codec::Receive::Frame(f)=>{drained=true;if !output(f)? {return Ok(());}}
                    codec::Receive::End if item.is_none()=>return Ok(()),
                    codec::Receive::End=>return Err("Premature end of local stream".into()),
                    codec::Receive::NeedInput=>break,
                }
            }
            match sent {
                codec::Send::Accepted if item.is_some()=>break,
                codec::Send::Accepted=>return Err("Local decoder did not finish draining".into()),
                codec::Send::DrainFirst if drained=>continue, // retry the same whole packet
                codec::Send::DrainFirst=>return Err("Local decoder made no progress".into()),
            }
        }
    }
    Ok(())
}

fn epoch_end(sh:&Shared,epoch:u64) {
    let mut st=sh.lock();
    while st.epoch==epoch && !sh.stopped() {st=sh.wait(st,35);}
}

fn picture(sh:&Shared,epoch:u64,presentation:(i64,i64),frame:codec::VideoFrame)->Result<(),String> {
    let (pts,end)=presentation;
    if pts < 0 || end <= pts || !current(sh,epoch) {return Ok(());}
    let [w,h]=[frame.width as usize,frame.height as usize];
    if w==0||h==0||w>mp4::MAX_DIM as usize||h>mp4::MAX_DIM as usize
        ||w.checked_mul(h).and_then(|x|x.checked_mul(4))!=Some(frame.rgba.len()){
        return Err("Invalid local picture dimensions".into());
    }
    let mut st=sh.lock();
    while st.frames.len()>=crate::MAX_FRAMES && current(sh,epoch){st=sh.wait(st,25);}
    if st.epoch!=epoch || !current(sh,epoch){return Ok(());}
    // Do CPU conversion without blocking the UI's state lock.
    drop(st);
    let image=egui::ColorImage::from_rgba_unmultiplied([w,h],&frame.rgba);
    let mut st=sh.lock();
    if st.epoch!=epoch || !current(sh,epoch){return Ok(());}
    st.frames.push_back(crate::Frame{pts:pts as f64/1e6,image});
    st.local_frame_end = Some(end as f64/1e6);
    st.has_frame=true;
    drop(st);sh.notify();sh.repaint();Ok(())
}

// Called once per verified image before either worker consumes a target.
// Only a positive terminal interval can constrain a first seek. The decoder
// still has to produce the matching picture and the UI must submit it.
fn install_seek_end(st: &mut crate::St, spans: &[(i64,i64)]) {
    let Some(&(pts, end)) = spans.last() else { return; };
    if pts < 0 || end <= pts { return; }
    st.local_seek_end = Some(end as f64 / 1e6);
    // A seek may have arrived while the reader was validating this table.
    if let Some(target) = st.ordinary_local_target(st.target) {
        st.target = target;
        st.clock = target;
    }
}

fn video(sh:&Shared,t:&Track,b:&[u8],spans:&[(i64,i64)])->Result<(),String>{
    let mut dec=codec::Decoder::h264().map_err(|e|e.to_string())?;
    let selection = sh.local.as_ref().and_then(|c| c.selection_bounds());
    while !sh.stopped(){
        let (epoch,target)={let st=sh.lock();(st.epoch,(st.target*1e6).round() as i64)};
        dec.flush().map_err(|e|e.to_string())?;
        let mut covered = target;
        let mut previous_pts = None;
        run_epoch(sh,epoch,t,b,target,&mut dec,|f| match f {
            codec::Frame::Video(v) => {
                let source_pts = v.pts_us.ok_or("Decoded local picture has no presentation timestamp")?;
                let i = spans.binary_search_by_key(&source_pts, |s| s.0)
                    .map_err(|_| "Decoded picture does not match the verified sample timeline")?;
                if selection.is_some_and(|b| source_pts >= b.end_us) { return Ok(false); }
                let Some(presentation) = clipped_picture_span(spans[i],target,selection) else { return Ok(true); };
                if previous_pts.is_some_and(|p| p >= presentation.0) {
                    return Err("Decoded local picture timeline is not in presentation order".into());
                }
                // Metadata coverage alone is insufficient: every actually
                // decoded picture must cover the next selected instant.
                if selection.is_some() && presentation.0 != covered {
                    return Err("Decoded picture gap in authorized selection".into());
                }
                picture(sh, epoch, presentation, v)?;
                covered = presentation.1;
                previous_pts = Some(presentation.0);
                Ok(!selection.is_some_and(|b| covered == b.end_us))
            }
            _=>Err("Unexpected local audio in video track".into()),
        })?;
        if current(sh,epoch) {
            if selection.is_some_and(|b| covered != b.end_us) {
                return Err("Decoded selection ended before verified picture coverage".into());
            }
            let mut st=sh.lock();
            if st.epoch==epoch {st.video_eos=true;}
            drop(st);sh.notify();sh.repaint();epoch_end(sh,epoch);
        }
    }
    Ok(())
}

/// Each decoder lives wholly on its own worker. Scope joins all PCM work
/// before the reader's terminal receipt can become available.
pub(crate) fn play_verified(sh:&Arc<Shared>,movie:&mp4::Movie,bytes:&[u8])->Result<(),String>{
    let t=movie.video().ok_or("Missing local video")?;
    let spans = presentation_spans(t, || !sh.stopped()).ok_or("Invalid local picture timeline")?;
    let selection = sh.local.as_ref().ok_or("Missing local playback authorization")?.selection_bounds();
    if let Some(bounds) = selection {
        if !covered_selection(&spans,bounds) {
            return Err("No complete picture coverage of authorized selection".into());
        }
    } else {
        let mut st = sh.lock();
        if sh.stopped() { return Ok(()); }
        install_seek_end(&mut st, &spans);
    }
    std::thread::scope(|scope|{
        let audio_track = movie.audio().filter(|_| selection.is_none()
            || sh.local.as_ref().is_some_and(|c| c.selection_audio_available()));
        let aud=if let Some(a)=audio_track{
            let spawned=std::thread::Builder::new().name("local-codec-pcm".into()).spawn_scoped(scope,move||{
                let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||audio(sh,a,bytes)))
                    .unwrap_or_else(|_|Err("Local PCM worker stopped unexpectedly".into()));
                 if let Err(e)=&result {
                     if selection.is_some() {
                         // Missing clock, codec or sink failure must never
                         // authorize guessed sound or kill the valid picture.
                         if !sh.stopped() { selection_silent(sh, sh.epoch(), true); }
                         return Ok(());
                     }
                     if !sh.stopped(){sh.fail(e.as_str());}
                 }
                 result
            });
            match spawned {
                Ok(worker) => Some(worker),
                Err(_) if selection.is_some() => { selection_silent(sh,sh.epoch(),true); None }
                Err(_) => return Err("Could not start local audio".into()),
            }
        }else{None};
        let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||video(sh,t,bytes,&spans)))
            .unwrap_or_else(|_|Err("Local picture worker stopped unexpectedly".into()));
        if let Err(e)=&result {if !sh.stopped(){sh.fail(e.as_str());}}
        if let Some(h)=aud {h.join().map_err(|_|"Could not join local audio")??;}
        result
    })
}

#[cfg(target_os="linux")]
fn audio(sh:&Shared,t:&Track,b:&[u8])->Result<(),String>{
    let Codec::Aac{config,..}=&t.codec else{return Err("Unsupported local audio".into());};
    let mut dec=codec::Decoder::aac(config).map_err(|e|e.to_string())?;
    while !sh.stopped(){
        let selection = sh.local.as_ref().and_then(|c| c.selection_bounds());
        let (epoch,target)={let st=sh.lock();(st.epoch,(st.target*1e6).round() as i64)};
        if selection.is_some() && !sh.local.as_ref().is_some_and(|c| c.selection_audio_permitted(epoch,target)) {
            // A silent preview has a video clock, no PCM sink. Each new epoch
            // is silent unless the exact bounded start was explicitly granted.
            selection_silent(sh, epoch, false);
            epoch_end(sh,epoch);
            continue;
        }
        {
            let mut st=sh.lock();
            if st.epoch != epoch || !current(sh,epoch) {continue;}
            st.audio=crate::Audio::Pending;
        }
        dec.flush().map_err(|e|e.to_string())?;
        let mut sink=Pcm::new(target,selection);
        let result=run_epoch(sh,epoch,t,b,target,&mut dec,|f|match f {
            codec::Frame::Audio(f)=>sink.write_frame(sh,epoch,f),
            _=>Err("Unexpected local picture in audio track".into()),
        });
        let result=result.and_then(|_|sink.drain(sh,epoch));
        // Always stop, flush and drop this sink before any new epoch can
        // create another one or the joined worker can release its lease.
        let cleared=sink.clear_sink();
        if !current(sh,epoch) {
            // Never open a newer sound sink after a failed old cleanup.
            if cleared.is_err() && selection.is_some() && !sh.stopped() {
                selection_silent(sh,sh.epoch(),true);
            }
            continue;
        }
        let result=result.and(cleared);
        if selection.is_some() {
            // A valid audio track may have no complete samples in this range.
            selection_silent(sh, epoch, result.is_err() || sink.next==0);
        } else {
            result?;
            let mut st=sh.lock();
            if st.epoch==epoch {
                st.audio_eos=true;
                // A short audio track must not freeze a longer video.
                st.audio=crate::Audio::Off;st.running=false;
            }
            drop(st);sh.notify();sh.repaint();
        }
        epoch_end(sh,epoch);
    }
    Ok(())
}

#[cfg(not(target_os="linux"))]
fn audio(_: &Shared,_: &Track,_: &[u8])->Result<(),String>{
    Err("Verified local codec is unavailable on this platform".into())
}

fn selection_silent(sh: &Shared, epoch: u64, failed: bool) {
    let Some(control) = &sh.local else { return; };
    let mut st = sh.lock();
    // Do not let a late old worker silently retire the newly granted epoch.
    if st.epoch != epoch { return; }
    control.retire_selection_audio(epoch, failed);
    st.audio = crate::Audio::Off;
    st.audio_eos = true;
    st.running = false;
    st.muted = true;
    st.volume = 0.0;
    drop(st);
    sh.notify();
    sh.repaint();
}

const PCM_RATE: i128 = 48_000;
const MICROS: i128 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PcmSlice {
    begin: usize, // complete stereo frames, not scalar samples
    end: usize,
    first: i64, // output frame index relative to the authorized start
}

fn ceil_div(n: i128, d: i128) -> i128 {
    n.div_euclid(d) + if n.rem_euclid(d) != 0 { 1 } else { 0 }
}

fn selection_sample_limit(bounds: crate::native_file::SelectionBounds) -> Option<i64> {
    let span = i128::from(bounds.end_us) - i128::from(bounds.start_us);
    let count = i64::try_from((span * PCM_RATE).div_euclid(MICROS)).ok()?;
    (count > 0).then_some(count)
}

/// Exact rational time, without floating point/nearest-rounding permission.
/// Admit the whole [sample onset, next onset) inside [a,b), then round its
/// output-grid destination UP and cap again so queued frames cannot straddle b.
fn selection_pcm_slice(bounds: crate::native_file::SelectionBounds, pts_us: i64, frames: usize) -> Option<PcmSlice> {
    let n = i128::try_from(frames).ok()?;
    let a = (i128::from(bounds.start_us) - i128::from(pts_us)) * PCM_RATE;
    let b = (i128::from(bounds.end_us) - i128::from(pts_us)) * PCM_RATE;
    let begin = ceil_div(a, MICROS).clamp(0, n);
    let end = b.div_euclid(MICROS).clamp(0, n);
    let first = ceil_div(begin * MICROS - a, MICROS).max(0);
    let limit = i128::from(selection_sample_limit(bounds)?);
    let len = (end - begin).min(limit - first);
    if len <= 0 { return None; }
    Some(PcmSlice { begin: usize::try_from(begin).ok()?,
        end: usize::try_from(begin + len).ok()?, first: i64::try_from(first).ok()? })
}

fn pcm_shape_valid(rate:u32,channels:u32,scalar_count:usize,finite:bool)->bool {
    rate==48_000 && channels==2 && scalar_count%2==0 && scalar_count<=2*48_000 && finite
}

fn required_audio_pts(pts:Option<i64>)->Result<i64,&'static str> {
    pts.ok_or("Decoded local audio has no presentation timestamp")
}

fn pcm_write_count(limit: Option<i64>, next: i64, free: usize, frames: usize, permitted: bool) -> usize {
    if !permitted || next < 0 { return 0; }
    let room = limit.map_or(usize::MAX, |end| usize::try_from(end.saturating_sub(next).max(0)).unwrap_or(0));
    free.min(frames).min(480).min(room)
}

fn selection_packet_reaches_end(bounds: crate::native_file::SelectionBounds, pts: i64, frames: usize) -> bool {
    (i128::from(pts) - i128::from(bounds.end_us)) * PCM_RATE
        + frames as i128 * MICROS >= 0
}

#[cfg(target_os="linux")]
struct Pcm {
    base:i64,
    next:i64, // frame index relative to seek time, at the output sample rate
    out:Option<crate::pulse::Output>,
    started:bool,
    selection:Option<crate::native_file::SelectionBounds>,
    limit:Option<i64>,
}

#[cfg(target_os="linux")]
impl Drop for Pcm {
    fn drop(&mut self) { let _ = self.clear_sink(); }
}

#[cfg(target_os="linux")]
impl Pcm {
    fn new(base:i64, selection:Option<crate::native_file::SelectionBounds>)->Self {
        Self {base,next:0,out:None,started:false,selection,limit:selection.and_then(selection_sample_limit)}
    }

    fn allowed(&self, sh: &Shared, epoch: u64) -> bool {
        current(sh,epoch) && (self.selection.is_none() || self.limit.is_some()
            && sh.local.as_ref().is_some_and(|c|c.selection_audio_permitted(epoch,self.base)))
    }

    fn clear_sink(&mut self) -> Result<(),String> {
        self.started=false;
        if let Some(mut out)=self.out.take() {
            let stopped=out.stop();
            let reset=out.reset(); // attempt reset even if stop reports an error
            stopped.and(reset)?;
        }
        Ok(())
    }

    /// No output device is even opened before the matching video epoch is
    /// submitted to the same visible viewport and playback is requested.
    fn ready(&mut self,sh:&Shared,epoch:u64)->Result<bool,String>{
        while self.allowed(sh,epoch){
            let (play,volume)={let st=sh.lock();
                (!st.paused && st.last_poll.elapsed()<crate::UNSEEN
                 && sh.local.as_ref().is_some_and(|c|c.painted(epoch)),
                if st.muted{0.0}else{st.volume})};
            if !play {
                if self.started && self.selection.is_some() {
                    // Once audible, a lost presentation gate cannot retain
                    // server-side buffered PCM waiting for a later re-entry.
                    self.clear_sink()?;
                    selection_silent(sh,epoch,false);
                    return Ok(false);
                }
                if self.started {if let Some(out)=&mut self.out {out.stop()?;}self.started=false;}
                let mut st=sh.lock();if st.epoch==epoch{st.running=false;}
                drop(sh.wait(st,12));continue;
            }
            if self.selection.is_some() && volume <= 0.0 {
                self.clear_sink()?;
                selection_silent(sh,epoch,false);
                return Ok(false);
            }
            if !self.allowed(sh,epoch) { return Ok(false); }
            if self.out.is_none(){self.out=Some(crate::pulse::Output::new(48000,2)?);}
            if !self.allowed(sh,epoch){return Ok(false);}
            let out=self.out.as_mut().ok_or("No local PCM output")?;
            out.set_volume(volume)?;
            if !self.started{out.start()?;self.started=true;}
            return Ok(true);
        }
        Ok(false)
    }

    fn update(&mut self,sh:&Shared,epoch:u64)->Result<(),String>{
        if !self.allowed(sh,epoch) {return Ok(());}
        let Some(out)=&mut self.out else{return Ok(());};
        let pos=self.base as f64/1e6+out.played()?;
        let pos=self.selection.map_or(pos,|b|pos.min(b.end_us as f64/1e6));
        let mut st=sh.lock();
        if st.epoch==epoch && self.allowed(sh,epoch){
            st.audio=crate::Audio::On;st.clock=pos.max(st.clock);
            st.clock_at=Instant::now();st.running=self.started && !st.paused;
        }
        Ok(())
    }

    fn write_samples(&mut self,sh:&Shared,epoch:u64,mut pcm:&[f32])->Result<(),String>{
        if pcm.len()%2 != 0 {return Err("Incomplete stereo sample".into());}
        while !pcm.is_empty() && self.ready(sh,epoch)?{
            if pcm_write_count(self.limit,self.next,usize::MAX,pcm.len()/2,self.allowed(sh,epoch))==0 { break; }
            let free=self.out.as_ref().ok_or("No local PCM output")?.free()? as usize;
            let n=pcm_write_count(self.limit,self.next,free,pcm.len()/2,self.allowed(sh,epoch));
            if n>0 && self.allowed(sh,epoch){
                // Last check immediately before bounded complete stereo
                // frames reach the actual sink, including synthesized gaps.
                self.out.as_mut().ok_or("No local PCM output")?.write(&pcm[..n*2])?;
                self.next=self.next.checked_add(n as i64).ok_or("Invalid local PCM length")?;
                pcm=&pcm[n*2..];
            }
            self.update(sh,epoch)?;
            if n==0 {drop(sh.wait(sh.lock(),5));}
        }
        Ok(())
    }

    fn write_frame(&mut self,sh:&Shared,epoch:u64,f:codec::AudioFrame)->Result<bool,String>{
        if !pcm_shape_valid(f.rate,f.channels,f.pcm.len(),f.pcm.iter().all(|v|v.is_finite())) {
            return Err("Invalid local PCM output".into());
        }
        let pts=required_audio_pts(f.pts_us)?;
        if !self.allowed(sh,epoch) {return Ok(false);}
        if let Some(bounds)=self.selection {
            if let Some(slice)=selection_pcm_slice(bounds,pts,f.pcm.len()/2) {
                self.write_timed(sh,epoch,slice.first,&f.pcm[slice.begin*2..slice.end*2])?;
            }
            return Ok(self.allowed(sh,epoch)
                && self.limit.is_some_and(|limit|self.next<limit)
                && !selection_packet_reaches_end(bounds,pts,f.pcm.len()/2));
        }
        let delta=i128::from(pts)-i128::from(self.base);
        let first=i64::try_from((delta*48000 + if delta>=0{500000}else{-500000})/1_000_000)
            .map_err(|_|"Invalid local PCM timestamp")?;
        let n=(f.pcm.len()/2) as i64;
        let end=first.checked_add(n).ok_or("Invalid local PCM length")?;
        if end<=self.next{return Ok(true);}
        // Honor legitimate delayed tracks without constructing a huge buffer.
        // A timestamp far beyond the declared movie duration is invalid.
        let duration=sh.lock().duration;
        if first as f64/48000.0+self.base as f64/1e6>duration+1.0{
            return Err("Local audio timestamp is outside the movie".into());
        }
        self.write_timed(sh,epoch,first,&f.pcm)?;
        Ok(self.allowed(sh,epoch))
    }

    fn write_timed(&mut self, sh:&Shared, epoch:u64, first:i64, pcm:&[f32]) -> Result<(),String> {
        let n=(pcm.len()/2) as i64;
        let end=first.checked_add(n).ok_or("Invalid local PCM length")?;
        if end<=self.next{return Ok(());}
        let zeros=[0.0;960];
        while first>self.next && self.allowed(sh,epoch){
            let gap=(i128::from(first)-i128::from(self.next)).min(480) as usize;
            let before=self.next;
            self.write_samples(sh,epoch,&zeros[..gap*2])?;
            if self.next==before {return Ok(());}
        }
        let skip=(i128::from(self.next)-i128::from(first)).clamp(0,i128::from(n)) as usize;
        self.write_samples(sh,epoch,&pcm[skip*2..])
    }

    fn drain(&mut self,sh:&Shared,epoch:u64)->Result<(),String>{
        while self.allowed(sh,epoch) && self.out.is_some(){
            let queued=self.out.as_ref().ok_or("No local PCM output")?.queued()?;
            self.update(sh,epoch)?;
            if queued==0 || !self.ready(sh,epoch)?{break;}
            drop(sh.wait(sh.lock(),8));
        }
        Ok(())
    }
}

#[cfg(test)]
mod playback_contract {
    use super::*;

    #[test]
    fn w28_pcm_selection_drops_partial_samples_and_caps_output_grid() {
        use crate::native_file::SelectionBounds;
        let b=SelectionBounds{start_us:3_000_000,end_us:3_001_000}; // 48 frames
        assert_eq!(selection_sample_limit(b),Some(48));
        assert_eq!(selection_pcm_slice(b,2_999_500,48),Some(PcmSlice{begin:24,end:48,first:0}));
        assert_eq!(selection_pcm_slice(b,3_000_500,48),Some(PcmSlice{begin:0,end:24,first:24}));
        assert_eq!(selection_pcm_slice(b,3_000_001,48),Some(PcmSlice{begin:0,end:47,first:1}));
        assert_eq!(selection_pcm_slice(b,2_999_999,50),Some(PcmSlice{begin:1,end:48,first:1}));
        assert_eq!(selection_pcm_slice(b,3_001_000,48),None);
        assert_eq!(selection_pcm_slice(b,2_999_000,48),None);
        assert_eq!(selection_pcm_slice(b,i64::MAX,48),None);
        assert_eq!(selection_pcm_slice(b,i64::MIN,48),None);
        assert!(!selection_packet_reaches_end(b,3_000_000,47));
        assert!(selection_packet_reaches_end(b,3_000_000,48));
    }

    #[test]
    fn w28_pcm_discontinuities_keep_absolute_nonzero_start_and_stereo_frame_indices() {
        use crate::native_file::SelectionBounds;
        let b=SelectionBounds{start_us:10_000_000,end_us:11_000_000};
        for (pts,frames,first) in [(10_000_000,480,0),(10_020_000,480,960),(10_990_000,960,47_520)] {
            let slice=selection_pcm_slice(b,pts,frames).unwrap();
            assert_eq!(slice.first,first);
            assert_eq!((slice.end-slice.begin)*2,960);
            assert!(slice.first+(slice.end-slice.begin) as i64<=selection_sample_limit(b).unwrap());
        }
        assert!(selection_pcm_slice(b,10_999_999,2).is_none());
        assert!(selection_sample_limit(SelectionBounds{start_us:11,end_us:10}).is_none());
    }

    #[test]
    fn w28_timing_failure_and_incomplete_stereo_are_rejected_without_audio_buffers() {
        assert_eq!(required_audio_pts(Some(-250)),Ok(-250));
        assert!(required_audio_pts(None).is_err());
        assert!(pcm_shape_valid(48_000,2,960,true));
        assert!(!pcm_shape_valid(44_100,2,960,true));
        assert!(!pcm_shape_valid(48_000,1,960,true));
        assert!(!pcm_shape_valid(48_000,2,959,true));
        assert!(!pcm_shape_valid(48_000,2,96_002,true));
        assert!(!pcm_shape_valid(48_000,2,960,false));
    }

    #[test]
    fn w28_final_queue_count_caps_gaps_and_payload_and_refuses_retired_permission() {
        let limit=Some(48_000);
        assert_eq!(pcm_write_count(limit,0,4_800,1_000,true),480);
        assert_eq!(pcm_write_count(limit,47_990,100,100,true),10);
        assert_eq!(pcm_write_count(limit,48_000,100,100,true),0);
        assert_eq!(pcm_write_count(limit,48_001,100,100,true),0);
        assert_eq!(pcm_write_count(limit,0,100,100,false),0); // revoked/old epoch, even if sink has space
        assert_eq!(pcm_write_count(limit,-1,100,100,true),0);
        assert_eq!(pcm_write_count(None,48_001,100,100,true),100); // ordinary playback unchanged
    }

    #[test]
    fn pts_is_not_dts_and_edit_delay_is_applied_before_rescaling(){
        let sample=mp4::Sample{offset:0,size:1,dts:9000,cts:-900,duration:10,key:true};
        assert_eq!(times(&sample,90,90000),Some((89_000,99_000)));
        assert_eq!(times(&sample,0,0),None);
        let bad=mp4::Sample{dts:i64::MAX,cts:1,..sample};
        assert_eq!(times(&bad,0,1),None);
    }

    #[test]
    fn seek_packet_prepends_current_parameter_sets_and_rejects_trailing_bytes(){
        let mut out=Vec::new();
        let(s,p)=(vec![vec![0x67]],vec![vec![0x68]]);
        assert!(avc_packet(&[1,0x65],1,Some((&s,&p)),&mut out));
        assert_eq!(out,[0,0,0,1,0x67,0,0,0,1,0x68,0,0,0,1,0x65]);
        assert!(!avc_packet(&[1,0x65,2,0x41],1,None,&mut out));
        let sample=mp4::Sample{offset:usize::MAX,size:2,dts:0,cts:0,duration:1,key:true};
        assert!(sample_bytes(&sample,&[]).is_none());
    }
}
