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
pub(crate) fn valid_video_index(track: &Track, len: usize, live: impl Fn() -> bool) -> bool {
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
        if sample.size == 0 || sample.size > MAX_ACCESS_UNIT || end > len { return false; }
        previous_dts = Some(sample.dts);
        previous_end = end;
    }
    live()
}

pub(crate) fn validate_access_units(track: &Track, bytes: &[u8], live: impl Fn() -> bool) -> bool {
    let Codec::H264 { nal_len, .. } = &track.codec else { return false; };
    valid_video_index(track, bytes.len(), &live) && track.samples.iter().all(|s|
        live() && sample_bytes(s, bytes).is_some_and(|data| complete_nals(data, *nal_len))) && live()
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
    fn w52_indexed_first_tail_seek_uses_last_pts_and_its_decode_predecessor() {
        use crate::mp4::{Track, Codec, Sample};
        let mut track=Track::local_index(1,1_000,
            Codec::H264{nal_len:4,sps:vec![],pps:vec![]},16,16).unwrap();
        track.duration=8_000; // nominal can extend beyond the video picture tail
        track.delay=10;
        let s=|dts,cts,duration,key| Sample{offset:0,size:1,dts,cts,duration,key};
        track.samples=vec![
            s(100,0,40,true),
            s(1_000,0,81,true),
            s(2_000,5_000,43,false), // latest presentation, before next key in decode order
            s(3_000,0,57,true),
        ];
        let (spans, tail)=super::presentation_timeline(&track, || true).unwrap();
        assert_eq!(spans[0],(90_000,130_000)); // nonzero start, edit delay, VFR
        assert_eq!(spans.last().copied(),Some((6_990_000,7_033_000)));
        let indexed=tail.unwrap();
        assert_eq!(indexed.start,1);
        assert_eq!(indexed.plan_for(7_032_999),Some(super::TailPlan{start:1,prefix_end:6_990_000}));
        assert_eq!(super::seek_start(&track,7_032_999, || true),Some(3), "PTS-only key choice can omit the last picture");
        assert!(indexed.plan_for(6_989_999).is_none());
        assert!(indexed.plan_for(7_033_000).is_none());

        let bounds = crate::native_file::SelectionBounds { start_us: 7_000_000, end_us: 7_010_000 };
        assert!(covered_selection(&spans, bounds));
        assert_eq!(super::seek_start(&track, bounds.start_us, || true), Some(3));
        assert_eq!(super::selection_seek_start(&track, &spans, bounds.start_us, bounds, || true), Some(1));
        assert_eq!(super::selection_seek_start(&track, &spans, bounds.end_us - 1, bounds, || true), Some(1));
        assert_eq!(super::selection_seek_start(&track, &spans, bounds.end_us, bounds, || true), None);

        let sh=crate::Player::new_shared(&egui::Context::default(),Default::default(),None);
        let mut st=sh.lock();
        st.duration=8.0;
        st.local_index_tail=tail;
        st.ready=true;
        // The actual ordinary seek function used by Player::seek already
        // knows the fence, both for the first right-end drag and skip-forward.
        for target in [8.0,7.999_999,6.9+5.0,7.5] {
            assert_eq!((st.ordinary_local_target(target).unwrap()*1e6).round() as i64,7_032_999);
        }
        assert_eq!(st.ordinary_local_target(3.123),Some(3.123));
        assert_eq!(st.ordinary_local_target(f64::NAN),None);
        assert!(!st.has_frame && !st.video_eos && st.local_frame_end.is_none() && st.local_seek_end.is_none());
        st.restart(0.0);
        assert_eq!(st.local_index_tail,tail);
        assert!(!st.has_frame && !st.video_eos);
        st.local_seek_end=Some(6.123); // actual decoder evidence wins over metadata
        assert_eq!((st.ordinary_local_target(8.0).unwrap()*1e6).round() as i64,6_122_999);
        drop(st);
        let reopened=crate::Player::new_shared(&egui::Context::default(),Default::default(),None);
        let mut state=reopened.lock();
        state.duration=8.0; // identical duration, distinct verified source
        assert_eq!(state.local_index_tail,None);
        assert_eq!(state.ordinary_local_target(7.5),Some(7.5));
    }

    #[test]
    fn w52_trim_seek_keeps_reordered_interior_picture_and_rejects_a_gap() {
        use crate::mp4::{Codec, Sample, Track};
        use crate::native_file::SelectionBounds;

        let mut track = Track::local_index(1, 1_000,
            Codec::H264 { nal_len: 4, sps: vec![], pps: vec![] }, 16, 16).unwrap();
        track.duration = 8_000;
        track.delay = 10;
        let s = |dts, cts, duration, key| Sample { offset: 0, size: 1, dts, cts, duration, key };
        track.samples = vec![
            s(100, 0, 50, true),
            s(1_000, 0, 35, true),
            s(2_000, 3_000, 43, false), // 4990..5033ms, in the prior decode GOP
            s(3_000, 1_957, 43, true),  // 4947..4990ms, earlier PTS but later in decode order
            s(4_000, 2_000, 40, true),  // 5990..6030ms leaves a genuine gap
        ];
        let spans = presentation_spans(&track, || true).unwrap();
        let bounds = SelectionBounds { start_us: 4_980_000, end_us: 5_020_000 };
        assert!(covered_selection(&spans, bounds));
        // Before the PTS boundary both pictures are required; inside the
        // reordered picture the same earlier key is its decode predecessor.
        assert_eq!(super::seek_start(&track, 4_990_000, || true), Some(3));
        for target in [4_980_000, 4_989_999, 4_990_000, 5_019_999] {
            assert_eq!(super::selection_seek_start(&track, &spans, target, bounds, || true), Some(1));
        }
        let earlier_only = SelectionBounds { end_us: 4_990_000, ..bounds };
        assert_eq!(super::selection_seek_start(&track, &spans, bounds.start_us, earlier_only, || true), Some(3));
        let gap = SelectionBounds { start_us: 5_033_000, end_us: 6_000_000 };
        assert!(!covered_selection(&spans, gap));
        assert_eq!(super::selection_seek_start(&track, &spans, gap.start_us, gap, || true), None);
        assert_eq!(super::selection_seek_start(&track, &spans, bounds.start_us, bounds, || false), None);
    }

    #[test]
    fn w52_eof_head_tail_burst_retires_index_work_without_caching_a_miss() {
        use crate::mp4::{Codec, Sample, Track};
        use std::{cell::Cell, sync::atomic::Ordering};
        let sh = crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        let seek = |target| {
            let mut st = sh.lock();
            st.duration = 256.0;
            st.restart(target);
            sh.epoch.store(st.epoch, Ordering::Release);
            st.epoch
        };
        let mut t = Track::local_index(1, 1, Codec::H264 {
            nal_len: 4, sps: vec![], pps: vec![],
        }, 16, 16).unwrap();
        t.duration = 256;
        t.samples = (0..256).map(|i| Sample { offset: i, size: 1, dts: i as i64,
            cts: 0, duration: 1, key: i % 4 == 0 }).collect();
        let spans = super::presentation_spans(&t, || true).unwrap();
        sh.lock().video_eos = true;
        let old = seek(250.0);
        let visits = Cell::new(0);
        let mut cache = None;
        assert!(!super::TailPlan::cache_for_epoch(&mut cache, &t, &spans, || {
            visits.set(visits.get() + 1);
            if visits.get() == 12 { seek(0.0); }
            super::current(&sh, old)
        }));
        assert!(visits.get() < 20 && cache.is_none());
        let head = sh.epoch();
        let head_reads = Cell::new(0);
        assert_eq!(super::seek_start(&t, 0, || {
            head_reads.set(head_reads.get() + 1);
            super::current(&sh, head)
        }), Some(0));
        assert_eq!(head_reads.get(), 1);
        let reverse_reads = Cell::new(0);
        assert_eq!(super::seek_start(&t, 1_000_000, || {
            reverse_reads.set(reverse_reads.get() + 1);
            if reverse_reads.get() == 4 { seek(250.0); }
            super::current(&sh, head)
        }), None);
        assert_eq!(reverse_reads.get(), 4);
        let latest = sh.epoch();
        assert!(super::TailPlan::cache_for_epoch(&mut cache, &t, &spans,
            || super::current(&sh, latest)));
        assert_eq!(cache.flatten().unwrap().start_for(255_000_000), Some(248));
        for (epoch, ink) in [(old, 11), (head, 22), (latest, 33)] {
            super::picture(&sh, epoch, (250_000_000, 251_000_000), crate::local_codec::VideoFrame {
                pts_us: Some(250_000_000), width: 1, height: 1, rgba: vec![ink, 0, 0, 255],
            }).unwrap();
        }
        let st = sh.lock();
        assert!(!st.video_eos);
        assert_eq!(st.frames.len(), 1);
        assert_eq!(st.frames[0].image.pixels[0].r(), 33);
    }

    #[test]
    fn w52_unproved_last_interval_never_creates_a_first_tail_fence() {
        use crate::mp4::{Track,Codec,Sample};
        let mut track=Track::local_index(1,1_000,
            Codec::H264{nal_len:4,sps:vec![],pps:vec![]},16,16).unwrap();
        track.duration=100;
        track.samples=vec![
            Sample{offset:0,size:1,dts:10,cts:0,duration:20,key:true},
            Sample{offset:1,size:1,dts:70,cts:0,duration:0,key:false},
        ];
        let (spans, tail)=super::presentation_timeline(&track,||true).unwrap();
        assert_eq!(spans,vec![(10_000,30_000),(70_000,70_000)]);
        assert_eq!(tail,None,"unknown final duration cannot borrow earlier interval");
        track.samples[1].duration=30;
        track.duration=70;
        assert_eq!(super::presentation_timeline(&track,||true).unwrap().1,None);
        track.duration=0;
        assert!(super::presentation_timeline(&track,||true).is_none());
        track.duration=100;
        assert!(super::presentation_timeline(&track,||false).is_none());
        track.samples[1].dts=10;
        assert!(super::presentation_timeline(&track,||true).is_none(),"ambiguous duplicate PTS");
    }

    // A fake decoder call may finish synchronously after a user-thread
    // seek (modelled here by advancing the real Shared clock in the call).
    #[test]
    fn w52_codec_calls_discard_stale_success_error_and_eof() {
        use std::sync::atomic::Ordering;
        let sh = crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        let advance = |target| {
            let mut st = sh.lock();
            st.duration = 8.0;
            st.restart(target);
            sh.epoch.store(st.epoch, Ordering::Release);
            st.epoch
        };
        let first = advance(1.0);
        assert_eq!(super::codec_epoch_call(&sh, first, || {
            advance(6.0);
            Ok("late accepted AU")
        }), Ok(None));
        let second = sh.epoch();
        assert_eq!(super::codec_epoch_call::<()>(&sh, second, || {
            advance(0.5);
            Err("late codec failure".into())
        }), Ok(None));
        let third = sh.epoch();
        assert!(super::codec_epoch_call(&sh, third, || {
            advance(4.0);
            Ok(crate::local_codec::Receive::End)
        }).unwrap().is_none());
        let latest = sh.epoch();
        assert_eq!(super::codec_epoch_call(&sh, latest, || Ok(42)), Ok(Some(42)));
        assert_eq!(super::decode_epoch_result(&sh, third, Ok(42)), Ok(None));
        assert_eq!(super::decode_epoch_result(&sh, latest, Ok(42)), Ok(Some(42)));
        assert_eq!(sh.lock().target, 4.0);
        assert!(!sh.stopped());
        {
            let st = sh.lock();
            assert!(st.error.is_none() && !st.video_eos);
        }
        assert_eq!(super::codec_epoch_call::<()>(&sh, first, || panic!("retired call entered")), Ok(None));
    }

    #[test]
    fn w52_flush_return_and_publication_stay_bound_to_call_epoch() {
        use std::sync::atomic::Ordering;
        let sh = crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        let seek = |target| {
            let mut st = sh.lock();
            st.duration = 8.0;
            st.restart(target);
            sh.epoch.store(st.epoch, Ordering::Release);
            st.epoch
        };
        let first = seek(1.0);
        let flush = super::codec_epoch_call::<()>(&sh, first, || {
            seek(2.0);
            Err("retired flush failure".into())
        });
        assert_eq!(flush, Ok(None), "flush crossing seek cannot become the successor's error");
        let second = sh.epoch();
        let before_publish = super::codec_epoch_call::<()>(&sh, second, ||
            Err("flush returned before publish".into())).unwrap_err();
        let third = seek(3.0);
        // The same race after return, but before publication, is fenced too.
        assert_eq!(super::decode_epoch_result::<()>(&sh, second, Err(before_publish)), Ok(None));
        assert!(sh.lock().error.is_none() && !sh.stopped());
        assert_eq!(super::codec_epoch_call(&sh, third, || Ok(())), Ok(Some(())));
        assert_eq!(super::decode_epoch_result(&sh, third, Ok(())), Ok(Some(())));
        let late = super::codec_epoch_call::<()>(&sh, third, || {
            sh.stop.store(true, Ordering::Release);
            Err("retired by stop".into())
        });
        assert_eq!(late, Ok(None));
        assert!(sh.lock().error.is_none());
        assert_eq!(super::decode_epoch_result::<()>(&sh, third, Err("late".into())), Ok(None));
    }

    #[test]
    fn w52_seek_frames_and_pcm_eof_are_bound_to_current_epoch_and_source() {
        use std::sync::atomic::Ordering;
        let ctx = egui::Context::default();
        let old = crate::Player::new_shared(&ctx, Default::default(), None);
        let new = crate::Player::new_shared(&ctx, Default::default(), None);
        // Distinct Shared values can have identical epochs and timestamps.
        let seek = |sh: &crate::Shared, t| {
            let mut st = sh.lock();
            st.duration = 8.0;
            st.restart(t);
            st.audio = crate::Audio::Pending;
            sh.epoch.store(st.epoch, Ordering::Release);
            st.epoch
        };
        let frame = |pts, ink| crate::local_codec::VideoFrame {
            pts_us: Some(pts), width: 1, height: 1, rgba: vec![ink, 0, 0, 255],
        };
        let e1 = seek(&old, 2.0);
        let e2 = seek(&old, 7.0);
        let e3 = seek(&old, 2.0);
        let other = seek(&new, 2.0);
        assert_eq!(e1, other);
        super::picture(&old, e1, (2_000_000, 2_020_000), frame(2_000_000, 11)).unwrap();
        super::picture(&old, e2, (7_000_000, 7_020_000), frame(7_000_000, 22)).unwrap();
        super::ordinary_silent(&old, e2);
        {
            let st = old.lock();
            assert!(st.frames.is_empty() && !st.audio_eos);
        }
        super::picture(&new, other, (2_000_000, 2_020_000), frame(2_000_000, 33)).unwrap();
        super::picture(&old, e3, (2_000_000, 2_020_000), frame(2_000_000, 44)).unwrap();
        super::ordinary_silent(&old, e3);
        assert_eq!(old.lock().frames.front().unwrap().image.pixels[0].r(), 44);
        assert_eq!(new.lock().frames.front().unwrap().image.pixels[0].r(), 33);
        assert!(old.lock().audio_eos && !new.lock().audio_eos);
        // A genuine current failure irrevocably closes only the old source.
        assert!(super::decode_epoch_result::<()>(&old, e3, Err("current error".into())).is_err());
        assert!(old.stopped());
        assert!(!new.stopped() && new.lock().error.is_none());
        // Fresh authorization/playback instance is independent of failed or
        // later-returning old workers even when its numeric epoch is reused.
        let reopened = crate::Player::new_shared(&ctx, Default::default(), None);
        let e_reopened = seek(&reopened, 2.0);
        assert_eq!(e_reopened, other);
        assert_eq!(super::decode_epoch_result::<()>(&old, e3, Err("late old error".into())), Ok(None));
        super::picture(&reopened, e_reopened, (2_000_000, 2_020_000), frame(2_000_000, 55)).unwrap();
        assert_eq!(reopened.lock().frames.front().unwrap().image.pixels[0].r(), 55);
        assert!(!reopened.stopped() && reopened.lock().error.is_none());
    }

    #[test]
    fn w52_retired_decode_error_cannot_fail_a_successor_seek() {
        use std::sync::atomic::Ordering;
        let sh = crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        let mut st = sh.lock();
        st.duration = 8.0;
        st.restart(1.25);
        sh.epoch.store(st.epoch, Ordering::Release);
        st.restart(6.0);
        let newest = st.epoch;
        sh.epoch.store(newest, Ordering::Release);
        drop(st);

        for retired in 0..newest {
            // A codec call entered in an older epoch and returned an error
            // only after the latest user seek took the state lock.
            assert!(super::decode_epoch_result::<()>(&sh, retired,
                Err("retired synthetic codec result".into())).unwrap().is_none());
            assert!(!sh.stopped() && sh.lock().error.is_none());
        }
        assert_eq!(sh.lock().target, 6.0);
        assert_eq!(super::decode_epoch_result(&sh, newest, Ok(6)), Ok(Some(6)));
        assert_eq!(super::decode_epoch_result::<()>(&sh, newest, Err("current failure".into())),
            Err("current failure".into()));
        assert!(sh.stopped());
        assert_eq!(sh.lock().error.as_deref(), Some("current failure"));
    }

    #[test]
    fn w52_first_interior_tail_gap_uses_only_current_drained_picture() {
        use super::{PictureReadback, PresentableTail, TailPlan, apply_presentable_tail};
        use std::sync::atomic::Ordering;

        let sh = crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        let end = 7_230_000;
        let target = 7_900_000; // interior of nominal tail; neither 8.0 nor its final tick
        let frame = |pts| crate::local_codec::VideoFrame {
            pts_us: Some(pts), width: 1, height: 1, rgba: vec![255; 4],
        };
        {
            let mut st = sh.lock();
            st.duration = 8.0;
            st.target = st.ordinary_local_target(7.9).unwrap();
            st.paused = true;
            assert_eq!(st.local_seek_end, None);
            assert!(!st.video_eos && !st.has_frame);
        }
        let plan = Some(TailPlan { start: 3, prefix_end: 7_150_000 });
        let mut receipt = PictureReadback::new(target);
        receipt.observe((7_170_000, 7_180_000), &frame(7_170_000)).unwrap();
        receipt.observe((7_200_000, end), &frame(7_200_000)).unwrap();
        // Indexed packets without a positive presentable interval cannot
        // replace the actually decoded picture, even after audio outlasts it.
        receipt.observe((7_250_000, 7_250_000), &frame(7_250_000)).unwrap();
        assert_eq!(receipt.tail(3, plan), None);
        receipt.drained = true;
        assert_eq!(receipt.tail(4, plan), None);
        assert_eq!(receipt.tail(3, Some(TailPlan { start: 3, prefix_end: 7_205_000 })), None);
        let tail = receipt.tail(3, plan).unwrap();
        assert_eq!(tail, PresentableTail { pts: 7_200_000, end });
        assert_eq!(apply_presentable_tail(&sh, 0, target, tail, false).unwrap(), None);
        assert_eq!(apply_presentable_tail(&sh, 0, target-1, tail, true).unwrap(), None);
        assert_eq!(apply_presentable_tail(&sh, 0, target, tail, true).unwrap(), Some(1));
        {
            let st = sh.lock();
            assert_eq!(st.target, 7.2);
            assert_eq!(st.clock, 7.2);
            assert_eq!(st.local_seek_end, Some(7.23));
            assert_eq!((st.ordinary_local_target(7.9).unwrap() * 1e6).round() as i64, 7_229_999);
            assert!(st.paused && !st.running);
            assert!(st.frames.is_empty() && !st.has_frame && !st.video_eos && !st.audio_eos);
            assert_eq!(st.local_frame_end, None);
            assert_eq!(st.duration, 8.0);
        }
        assert_eq!(sh.epoch(), 1);
        super::picture(&sh, 0, (tail.pts,end), frame(tail.pts)).unwrap();
        assert!(sh.lock().frames.is_empty());
        assert_eq!(apply_presentable_tail(&sh, 0, target, tail, true).unwrap(), None);
        super::picture(&sh, 1, (tail.pts,end), frame(tail.pts)).unwrap();
        let st = sh.lock();
        assert_eq!(st.frames.front().unwrap().pts, 7.2);
        assert_eq!(st.local_frame_end, Some(7.23));
        assert!(st.has_frame && !st.video_eos && st.paused);
        drop(st);
        sh.stop.store(true, Ordering::Release);
        assert_eq!(apply_presentable_tail(&sh, 1, 7_200_000, tail, true).unwrap(), None);

        let replacement = crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        let mut st = replacement.lock();
        st.duration = 8.0;
        assert_eq!(st.local_seek_end, None);
        assert_eq!(st.ordinary_local_target(7.9), Some(7.9));
    }

    #[test]
    fn m47p_paused_tail_reverse_seek_and_same_epoch_replacement_keep_current_output() {
        use super::{PictureReadback, TailPlan, apply_presentable_tail, codec_epoch_call,
            decode_epoch_result, ordinary_silent, picture};
        use std::sync::atomic::Ordering;

        let ctx = egui::Context::default();
        let source = crate::Player::new_shared(&ctx, Default::default(), None);
        let replacement = crate::Player::new_shared(&ctx, Default::default(), None);
        // Synthetic packet publication, no native decoder, device or worker.
        // Use the same ordinary target/restart sequence as Player::seek.
        let seek = |sh: &crate::Shared, requested: f64| {
            let mut st = sh.lock();
            let target = st.ordinary_local_target(requested).unwrap();
            st.restart(target);
            st.target = target;
            st.clock = target;
            sh.epoch.store(st.epoch, Ordering::Release);
            st.epoch
        };
        let decoded = |pts, ink| crate::local_codec::VideoFrame {
            pts_us: Some(pts), width: 1, height: 1, rgba: vec![ink, 0, 0, 255],
        };
        let tail_span = (7_200_000, 7_230_000);
        {
            let mut st = source.lock();
            st.duration = 8.0;
            st.paused = true;
        }
        let tail_seek = seek(&source, 8.0);
        let requested = 7_999_999;
        let plan = Some(TailPlan { start: 3, prefix_end: 7_150_000 });
        let mut receipt = PictureReadback::new(requested);
        receipt.observe(tail_span, &decoded(tail_span.0, 20)).unwrap();
        assert!(receipt.tail(3, plan).is_none(), "an undrained readback is not a tail");
        receipt.drained = true;
        let tail = receipt.tail(3, plan).unwrap();
        let recovered = apply_presentable_tail(&source, tail_seek, requested, tail, true)
            .unwrap().expect("the decoded tail gap gets a fresh epoch");
        assert_ne!(recovered, tail_seek);
        picture(&source, tail_seek, tail_span, decoded(tail_span.0, 21)).unwrap();
        ordinary_silent(&source, tail_seek);
        {
            let st = source.lock();
            assert_eq!((st.target, st.clock), (7.2, 7.2));
            assert!(st.paused && !st.running && st.frames.is_empty() && !st.audio_eos);
        }

        picture(&source, recovered, tail_span, decoded(tail_span.0, 22)).unwrap();
        ordinary_silent(&source, recovered);
        {
            let mut st = source.lock();
            assert_eq!(st.frames[0].image.pixels[0].r(), 22);
            assert_eq!(st.local_frame_end, Some(7.23));
            assert!(st.audio_eos);
            // Simulate the current video worker receiving decoder EOF.
            st.video_eos = true;
            assert!(!crate::local_end_due(!st.paused, true, false, 7.23, st.local_frame_end));
        }

        let mut reverse = None;
        let late_eof = codec_epoch_call(&source, recovered, || {
            reverse = Some(seek(&source, 1.5));
            Ok(true)
        });
        assert_eq!(late_eof, Ok(None), "a retired codec return cannot finish the reverse seek");
        let reverse = reverse.unwrap();
        assert_eq!(apply_presentable_tail(&source, recovered, 7_200_000, tail, true).unwrap(), None);
        ordinary_silent(&source, recovered);
        picture(&source, recovered, tail_span, decoded(tail_span.0, 23)).unwrap();
        {
            let st = source.lock();
            assert_eq!((st.target, st.clock), (1.5, 1.5));
            assert!(st.paused && !st.running && !st.has_frame && st.frames.is_empty());
            assert!(!st.video_eos && !st.audio_eos && st.local_frame_end.is_none());
            assert_eq!(st.local_seek_end, Some(7.23), "same-source metadata is not an EOF receipt");
        }
        picture(&source, reverse, (1_500_000, 1_520_000), decoded(1_500_000, 33)).unwrap();
        assert_eq!(source.lock().frames[0].pts, 1.5);

        // A different clip has a fresh Shared; intentionally match numeric
        // generations to show that a live epoch is scoped to its own source.
        replacement.lock().duration = 3.0;
        for _ in 0..reverse {
            seek(&replacement, 0.25);
        }
        let next_epoch = replacement.epoch();
        assert_eq!(next_epoch, reverse);
        source.stop.store(true, Ordering::Release);
        assert_eq!(decode_epoch_result::<()>(&source, reverse, Err("retired source".into())), Ok(None));
        ordinary_silent(&source, reverse);
        picture(&source, reverse, (1_500_000, 1_520_000), decoded(1_500_000, 34)).unwrap();
        picture(&replacement, next_epoch, (250_000, 270_000), decoded(250_000, 44)).unwrap();
        {
            let mut st = replacement.lock();
            st.paused = false; // resume intent; no device or wall-clock playback
            assert_eq!((st.target, st.clock), (0.25, 0.25));
            assert_eq!((st.frames[0].pts, st.frames[0].image.pixels[0].r()), (0.25, 44));
            assert_eq!(st.local_frame_end, Some(0.27));
            assert!(st.local_seek_end.is_none() && st.error.is_none());
            assert!(!st.video_eos && !st.audio_eos);
            assert!(!crate::local_end_due(true, true, false, st.clock, st.local_frame_end));
        }
    }

    #[test]
    fn w52_tail_recovery_never_alters_an_interior_target() {
        use super::{PresentableTail, apply_presentable_tail};
        let sh = crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        {
            let mut st = sh.lock();
            st.duration = 8.0;
            st.target = 7.21;
        }
        let tail = PresentableTail { pts: 7_240_000, end: 7_250_000 };
        assert_eq!(apply_presentable_tail(&sh, 0, 7_210_000, tail, true).unwrap(), None);
        let st = sh.lock();
        assert_eq!(st.epoch, 0);
        assert_eq!(st.target, 7.21);
        assert_eq!(st.local_seek_end, None);
    }

    #[cfg(aurora_codec_fixture)]
    #[test]
    fn w52_real_codec_first_terminal_scrub_emits_source_pts_before_eof() {
        use crate::{local_codec,mp4::{Track,Codec,Sample}};
        assert!(local_codec::supported(),"pinned SDK decoder unavailable");
        let au=local_codec::synthetic_gray_au();
        // This access unit is original synthetic 16x16 gray, already
        // generated by the existing fixture. Convert its exact bounded NALs
        // to a one-sample MP4-track fixture in memory (no media file).
        let starts: Vec<_>=au.windows(4).enumerate()
            .filter_map(|(i,w)|(w==[0,0,0,1]).then_some(i)).collect();
        assert_eq!(starts.len(),3);
        let mut sps=Vec::new();
        let mut pps=Vec::new();
        let mut data=Vec::new();
        for (i,&start) in starts.iter().enumerate() {
            let nal=&au[start+4..starts.get(i+1).copied().unwrap_or(au.len())];
            match nal[0]&0x1f {
                7=>sps.push(nal.to_vec()),
                8=>pps.push(nal.to_vec()),
                5=>{
                    data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    data.extend_from_slice(nal);
                }
                _=>panic!("unexpected synthetic access unit"),
            }
        }
        let mut track=Track::local_index(1,1_000_000,Codec::H264{nal_len:4,sps,pps},16,16).unwrap();
        track.duration=8_000_000;
        track.samples=vec![Sample{offset:0,size:data.len(),dts:7_239_950,cts:50,duration:10_000,key:true}];
        assert!(super::validate_access_units(&track,&data,||true));
        let spans=super::presentation_spans(&track,||true).unwrap();
        assert_eq!(spans,vec![(7_240_000,7_250_000)]);
        let sh=crate::Player::new_shared(&egui::Context::default(),Default::default(),None);
        let target=7_925_000;
        {
            let mut st=sh.lock();
            st.duration=8.0;
            st.target=target as f64/1e6;
        }
        let mut dec=local_codec::Decoder::h264().unwrap();
        let plan = super::TailPlan::new(&track, &spans, || true);
        let start = plan.and_then(|plan| plan.start_for(target)).unwrap();
        let receipt=super::decode_video_epoch(&sh,0,&track,&data,&spans,target,start,None,&mut dec).unwrap();
        assert!(!receipt.presented && receipt.drained);
        let tail=receipt.tail(start,plan).unwrap();
        assert_eq!((tail.pts,tail.end),(7_240_000,7_250_000));
        let next=super::apply_presentable_tail(&sh,0,target,tail,true).unwrap().unwrap();
        dec.flush().unwrap();
        let read=super::decode_video_epoch(&sh,next,&track,&data,&spans,tail.pts,start,None,&mut dec).unwrap();
        assert!(read.presented && read.drained);
        let st=sh.lock();
        assert_eq!(st.frames.len(),1);
        let frame=st.frames.front().unwrap();
        assert_eq!(frame.pts,7.24);
        assert_eq!(frame.image.size,[16,16]);
        assert_eq!(st.local_frame_end,Some(7.25));
        assert!(!st.video_eos,"worker can publish actual picture before terminal UI status");
        assert!(st.has_frame);
    }

    #[cfg(aurora_codec_fixture)]
    #[test]
    fn w52_real_vfr_b_tail_drains_later_pts_than_packet_order() {
        use crate::{local_codec, mp4::{Codec, Sample, Track}};

        // Six original 16x16 gray synthetic H.264 AUs. The fixture's PTS
        // are VFR, with B pictures and delayed output after the last packet.
        // Source: lavfi color=gray:size=16x16:rate=25, trim=end_frame=6,
        // setpts=N*N+N, x264 b-adapt=0:bframes=2. No recorded user media.
        fn hex(input: &str) -> Vec<u8> {
            (0..input.len()).step_by(2)
                .map(|i| u8::from_str_radix(&input[i..i + 2], 16).unwrap()).collect()
        }
        let mut track = Track::local_index(1, 1_000, Codec::H264 {
            nal_len: 4, sps: vec![hex("6764000aacd95ec044000003000400000300c83c489658")],
            pps: vec![hex("68ebe3cb22c0")],
        }, 16, 16).unwrap();
        let mut data = Vec::new();
        for (dts, pts, packet) in [
            (0, 240, "0000000d6588840012fffef7addf813683"),
            (80, 720, "00000008419a236c413ffee0"),
            (240, 320, "00000008419e4178825fa181"),
            (320, 480, "00000008019e626a411fa680"),
            (480, 1440, "0000000f419a6549a84168994c14f04bfffee1"),
            (720, 1040, "00000008019e846a411fa681"),
        ] {
            let packet = hex(packet);
            track.samples.push(Sample {
                offset: data.len(), size: packet.len(), dts, cts: pts - dts,
                duration: 40, key: dts == 0,
            });
            data.extend_from_slice(&packet);
        }
        // A longer nominal clock (the fixture's 2.24s silent track) must
        // not become a picture. Deliberately do not open an audio sink.
        track.duration = 2_240;
        assert!(super::validate_access_units(&track, &data, || true));
        let spans = presentation_spans(&track, || true).unwrap();
        let plan = super::TailPlan::new(&track, &spans, || true);
        let sh = crate::Player::new_shared(&egui::Context::default(), Default::default(), None);
        let requested = 1_950_000;
        {
            let mut st = sh.lock();
            st.duration = 2.24;
            st.target = requested as f64 / 1e6;
            st.paused = true;
        }
        let start = plan.and_then(|plan| plan.start_for(requested)).unwrap();
        let mut codec = local_codec::Decoder::h264().unwrap();
        let first = super::decode_video_epoch(&sh, 0, &track, &data, &spans, requested,
            start, None, &mut codec).unwrap();
        assert!(first.drained && !first.presented);
        let tail = first.tail(start, plan).unwrap();
        assert_eq!((tail.pts, tail.end), (1_440_000, 1_480_000));
        let second = super::apply_presentable_tail(&sh, 0, requested, tail, true).unwrap().unwrap();
        codec.flush().unwrap();
        let decoded = super::decode_video_epoch(&sh, second, &track, &data, &spans,
            tail.pts, start, None, &mut codec).unwrap();
        assert!(decoded.drained && decoded.presented);
        let st = sh.lock();
        assert_eq!(st.frames.len(), 1);
        assert_eq!(st.frames.front().unwrap().pts, 1.44);
        assert_eq!(st.local_frame_end, Some(1.48));
        assert_eq!(st.local_seek_end, Some(1.48));
        assert!(st.paused && !st.video_eos);
        drop(st);

        // Same original synthetic VFR bitstream, new Shared (first seek,
        // never EOF-discovered). The indexed path succeeds on one decode
        // epoch instead of first decoding an empty nominal tail gap.
        let (spans, indexed)=super::presentation_timeline(&track,||true).unwrap();
        let indexed=indexed.unwrap();
        let fresh=crate::Player::new_shared(&egui::Context::default(),Default::default(),None);
        let target={
            let mut st=fresh.lock();
            st.duration=2.24;
            st.local_index_tail=Some(indexed);
            let target=st.ordinary_local_target(requested as f64/1e6).unwrap();
            st.target=target;
            (target*1e6).round() as i64
        };
        assert_eq!(target,1_479_999);
        let plan=indexed.plan_for(target).unwrap();
        codec.flush().unwrap();
        let decoded=super::decode_video_epoch(&fresh,0,&track,&data,&spans,target,
            plan.start,None,&mut codec).unwrap();
        assert!(decoded.presented && decoded.drained);
        assert_eq!(decoded.tail(plan.start,Some(plan)),Some(super::PresentableTail{pts:1_440_000,end:1_480_000}));
        let st=fresh.lock();
        assert_eq!(st.epoch,0);
        assert_eq!(st.frames.len(),1);
        assert_eq!(st.frames.front().unwrap().pts,1.44);
        assert_eq!(st.local_frame_end,Some(1.48));
        assert!(!st.video_eos && st.local_seek_end.is_none(),"actual paint and EOF remain separate");
    }

    #[test]
    fn w52_tail_plan_is_bounded_and_keeps_b_picture_preroll() {
        use crate::mp4::{Track,Codec,Sample};
        let mut t=Track::local_index(1,1_000_000,
            Codec::H264{nal_len:4,sps:vec![],pps:vec![]},16,16).unwrap();
        t.duration=1_000_000;
        t.samples=(0..8).map(|i|Sample{offset:i,size:1,dts:i as i64*100_000,
            cts:0,duration:80_000,key:i%3==0}).collect();
        // A B picture decoded before the chosen sync has a later PTS;
        // the suffix is not sufficient to adjust a target in that interval.
        t.samples[2].cts=220_000;
        let spans=super::presentation_spans(&t,||true).unwrap();
        let plan=super::TailPlan::new(&t,&spans,||true).unwrap();
        assert_eq!(plan.start,3);
        assert_eq!(plan.prefix_end,500_000);
        assert_eq!(plan.start_for(480_000),None);
        assert_eq!(plan.start_for(789_000),Some(3));

        t.samples[6].size=super::TAIL_MAX_BYTES;
        assert!(super::TailPlan::new(&t,&spans,||true).is_none());
        assert!(super::TailPlan::new(&t,&spans,||false).is_none());

        let count=super::TAIL_MAX_AUS+1;
        t.samples=(0..count).map(|i|Sample{offset:i,size:1,dts:i as i64*1000,
            cts:0,duration:1000,key:i==0}).collect();
        let spans=super::presentation_spans(&t,||true).unwrap();
        assert!(super::TailPlan::new(&t,&spans,||true).is_none());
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
    presentation_timeline(track, live).map(|(spans, _)| spans)
}

/// An indexed candidate is a positioning fence, not a decoded or painted
/// picture receipt. Its decode predecessor comes from the very same verified
/// sample table (DTS order), not the key with the latest eligible PTS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IndexedTail {
    pts_us: i64,
    end_us: i64,
    start: usize,
}

impl IndexedTail {
    fn new((pts_us, end_us): (i64,i64), start: usize) -> Option<Self> {
        // The Player/codec exchange seconds as f64 but submit whole
        // microseconds. Decline a tail whose final tick cannot round-trip.
        let exact = |us: i64| ((us as f64 / 1e6) * 1e6).round() as i64 == us;
        (pts_us >= 0 && end_us > pts_us && end_us <= (1_i64 << 53)
            && exact(pts_us) && exact(end_us) && exact(end_us - 1))
            .then_some(Self { pts_us, end_us, start })
    }

    pub(crate) fn bound_target(self, requested: f64) -> f64 {
        requested.min((self.end_us - 1) as f64 / 1e6)
    }

    fn plan_for(self, target: i64) -> Option<TailPlan> {
        (target >= self.pts_us && target < self.end_us).then_some(TailPlan {
            start: self.start,
            // Every earlier indexed PTS is strictly smaller; the sorted
            // intervals are capped by their successor, so no excluded
            // earlier interval can extend beyond this last PTS.
            prefix_end: self.pts_us,
        })
    }
}

pub(crate) fn presentation_timeline(track: &Track, live: impl Fn() -> bool)
    -> Option<(Vec<(i64,i64)>, Option<IndexedTail>)>
{
    if track.samples.is_empty() || track.samples.len() > mp4::MAX_SAMPLES { return None; }
    let movie_end = clock_us(i64::try_from(track.duration).ok()?, track.timescale)?;
    if movie_end <= 0 { return None; }
    let mut spans = Vec::new();
    spans.try_reserve_exact(track.samples.len()).ok()?;
    let mut key_start = None;
    let mut last_index = None;
    for (index, sample) in track.samples.iter().enumerate() {
        if !live() { return None; }
        if sample.key { key_start = Some(index); }
        let start_ticks = sample.dts.checked_add(sample.cts)?.checked_sub(track.delay)?;
        let pts = clock_us(start_ticks, track.timescale)?;
        if last_index.is_none_or(|(last_pts, _)| pts > last_pts) {
            last_index = Some((pts, key_start));
        }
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
    // Do not promote an earlier positive interval when the actual last
    // indexed sample has unknown/zero duration or cannot be presented.
    let tail = spans.last().copied().zip(last_index).and_then(|(span, (pts, key))| {
        (span.0 == pts).then_some(())?;
        IndexedTail::new(span, key?)
    });
    live().then_some((spans, tail))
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

// A backend call can block across a seek or replacement. Do not hold the
// player lock in the codec, and discard BOTH late success (including EOF)
// and late failures. Publication itself still rechecks under the state lock.
fn codec_epoch_call<T>(sh: &Shared, epoch: u64, call: impl FnOnce() -> Result<T, String>)
    -> Result<Option<T>, String>
{
    if !current(sh, epoch) { return Ok(None); }
    let result = call();
    let st = sh.lock();
    if st.epoch != epoch || !current(sh, epoch) { return Ok(None); }
    result.map(Some)
}

/// A decoder can ask only for the current indexed sample. The descriptor
/// reader fills one reusable, bounded AU per worker; memory-backed playback
/// continues to borrow from the original verified image without copying.
pub(crate) trait PacketRead: Sync {
    fn packet<'a>(&'a self, sample: &mp4::Sample, scratch: &'a mut Vec<u8>,
        live: &dyn Fn() -> bool) -> Result<&'a [u8], String>;
}
impl PacketRead for Vec<u8> {
    fn packet<'a>(&'a self, sample: &mp4::Sample, _: &'a mut Vec<u8>,
        _: &dyn Fn() -> bool) -> Result<&'a [u8], String> {
        sample_bytes(sample, self).ok_or_else(|| "Invalid local packet range".into())
    }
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

fn seek_start(track: &Track, target: i64, live: impl Fn() -> bool) -> Option<usize> {
    if !live() { return None; }
    let video = track.is_video();
    let eligible = |s: &mp4::Sample| !video || s.key;
    // A confirmed key/sample at presentation zero needs no reverse walk.
    if target == 0 && track.samples.first().is_some_and(|s|
        eligible(s) && times(s, track.delay, track.timescale).is_some_and(|(pts, _)| pts == 0)) {
        return Some(0);
    }
    for (i, s) in track.samples.iter().enumerate().rev() {
        if !live() { return None; }
        if eligible(s) && times(s, track.delay, track.timescale).is_some_and(|(pts, _)| pts <= target) {
            return Some(i);
        }
    }
    live().then_some(0)
}

/// Select a decode start for an exact, already verified selection. A key
/// with an earlier PTS can occur *after* the covering picture in decode
/// order. Only the verified interval can identify that picture.
fn selection_seek_start(
    track: &Track,
    spans: &[(i64, i64)],
    target: i64,
    bounds: crate::native_file::SelectionBounds,
    live: impl Fn() -> bool,
) -> Option<usize> {
    if target < bounds.start_us || target >= bounds.end_us || !live() {
        return None;
    }
    let i = spans.partition_point(|span| span.0 <= target).checked_sub(1)?;
    let span = spans[i];
    if !clipped_picture_span(span, target, Some(bounds)).is_some_and(|(lo, _)| lo == target) {
        return None;
    }

    let mut key = None;
    let mut first = None;
    for (i, sample) in track.samples.iter().enumerate() {
        if !live() {
            return None;
        }
        if sample.key {
            key = Some(i);
        }
        let (pts, _) = times(sample, track.delay, track.timescale)?;
        // Prefer the covering picture's preceding key, unless a later
        // presentation inside this selection must be decoded even earlier.
        // The verified table has one interval per PTS and no selected gaps.
        if pts >= span.0 && pts < bounds.end_us && first.is_none() {
            first = Some(key?);
        }
        if pts == span.0 {
            return first.filter(|_| live());
        }
    }
    None
}

fn run_epoch(
    sh: &Shared, epoch: u64, track: &Track, bytes: &dyn PacketRead, target: i64,
    dec: &mut codec::Decoder, output: impl FnMut(codec::Frame) -> Result<bool, String>,
) -> Result<(), String> {
    let Some(start) = seek_start(track, target, || current(sh, epoch)) else { return Ok(()); };
    run_epoch_from(sh, epoch, track, bytes, start, dec, output).map(|_| ())
}

// True means the decoder acknowledged EOF after the last AU and all delayed
// pictures. Cancellation or an authorized early stop is not an EOF receipt.
fn run_epoch_from(
    sh: &Shared, epoch: u64, track: &Track, bytes: &dyn PacketRead, start: usize,
    dec: &mut codec::Decoder, mut output: impl FnMut(codec::Frame) -> Result<bool, String>,
) -> Result<bool, String> {
    let mut packet = Vec::new();
    let mut raw_scratch = Vec::new();
    for index in start..=track.samples.len() {
        if !current(sh,epoch) {return Ok(false);}
        let item = match track.samples.get(index) {
            None => None,
            Some(sample) => {
                let (pts,dts)=times(sample,track.delay,track.timescale).ok_or("Invalid local packet timestamp")?;
                let raw = bytes.packet(sample, &mut raw_scratch, &|| current(sh,epoch))?;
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
            if !current(sh,epoch) {return Ok(false);}
            let Some(sent) = codec_epoch_call(sh, epoch, || match item {
                Some((au,pts,dts))=>dec.submit(au,Some(pts),Some(dts)),
                None=>dec.finish(),
            }.map_err(|e|e.to_string()))? else { return Ok(false); };
            let mut drained=false;
            loop {
                let Some(received) = codec_epoch_call(sh, epoch, || dec.receive().map_err(|e|e.to_string()))?
                    else { return Ok(false); };
                match received {
                    codec::Receive::Frame(f)=>{drained=true;if !output(f)? {return Ok(false);}}
                    codec::Receive::End if item.is_none()=>return Ok(true),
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
    Ok(false)
}

fn epoch_end(sh:&Shared,epoch:u64) {
    let mut st=sh.lock();
    while st.epoch==epoch && !sh.stopped() {st=sh.wait(st,35);}
}

fn picture_dimensions(frame: &codec::VideoFrame) -> Result<[usize;2], String> {
    let [w,h]=[frame.width as usize,frame.height as usize];
    if w==0||h==0||w>mp4::MAX_DIM as usize||h>mp4::MAX_DIM as usize
        ||w.checked_mul(h).and_then(|x|x.checked_mul(4))!=Some(frame.rgba.len()){
        return Err("Invalid local picture dimensions".into());
    }
    Ok([w,h])
}

fn picture(sh:&Shared,epoch:u64,presentation:(i64,i64),frame:codec::VideoFrame)->Result<(),String> {
    let (pts,end)=presentation;
    if pts < 0 || end <= pts || !current(sh,epoch) {return Ok(());}
    let source_pts = frame.pts_us.ok_or("Decoded local picture has no presentation timestamp")?;
    if source_pts < 0 || source_pts > pts {return Err("Invalid local picture presentation".into());}
    // The ordinary player shows the actual decoded picture PTS, not the
    // requested clock within its interval. Selection preview alone needs
    // the clipped in-range presentation coordinate to keep its half-open
    // authorization fence; the decoder source PTS was checked separately.
    let display_pts = if sh.local.as_ref().and_then(|c| c.selection_bounds()).is_some() {
        pts
    } else { source_pts };
    let [w,h]=picture_dimensions(&frame)?;
    let mut st=sh.lock();
    while st.frames.len()>=crate::MAX_FRAMES && current(sh,epoch){st=sh.wait(st,25);}
    if st.epoch!=epoch || !current(sh,epoch){return Ok(());}
    // Do CPU conversion without blocking the UI's state lock.
    drop(st);
    let image=egui::ColorImage::from_rgba_unmultiplied([w,h],&frame.rgba);
    let mut st=sh.lock();
    if st.epoch!=epoch || !current(sh,epoch){return Ok(());}
    st.frames.push_back(crate::Frame{pts:display_pts as f64/1e6,image});
    let end_seconds = end as f64/1e6;
    st.local_frame_end = Some(end_seconds);
    st.has_frame=true;
    drop(st);sh.notify();sh.repaint();Ok(())
}

// Only an optional extra GOP of work for a seek near the end; ordinary
// playback is not pre-scanned or delayed for a second, full-file decode.
// The byte limit counts source AUs; Annex-B expansion still has its own cap.
const TAIL_MAX_AUS: usize = 480;
const TAIL_MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TailPlan {
    start: usize,
    prefix_end: i64,
}

impl TailPlan {
    fn new(track: &Track, spans: &[(i64, i64)], live: impl Fn() -> bool) -> Option<Self> {
        let mut bytes = 0usize;
        let mut preceding = None;
        let mut start = None;
        for (index, sample) in track.samples.iter().enumerate().rev().take(TAIL_MAX_AUS) {
            if !live() { return None; }
            bytes = bytes.checked_add(sample.size)?;
            if bytes > TAIL_MAX_BYTES { break; }
            if sample.key {
                if start.is_some() { preceding = Some(index); break; }
                start = Some(index);
            }
        }
        let start = preceding.or(start)?;
        let mut prefix_end = 0;
        // A decode-order suffix can still omit a late-presenting B picture.
        // It is only safe to use this suffix after all excluded intervals.
        // Checking the matching verified spans cannot turn one into a receipt.
        for sample in &track.samples[..start] {
            if !live() { return None; }
            let (pts, _) = times(sample, track.delay, track.timescale)?;
            let i = spans.binary_search_by_key(&pts, |span| span.0).ok()?;
            prefix_end = prefix_end.max(spans[i].1.max(pts));
        }
        live().then_some(Self { start, prefix_end })
    }

    // Outer None means unexamined; Some(None) means a *completed* scan found
    // no safe suffix. An abandoned scan must not poison the verified source.
    fn cache_for_epoch(cache: &mut Option<Option<Self>>, track: &Track, spans: &[(i64, i64)],
        live: impl Fn() -> bool) -> bool {
        if !live() { return false; }
        if cache.is_none() {
            let plan = Self::new(track, spans, &live);
            if !live() { return false; }
            *cache = Some(plan);
        }
        true
    }

    fn start_for(self, target: i64) -> Option<usize> {
        (target > 0 && target >= self.prefix_end).then_some(self.start)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PresentableTail {
    pts: i64,
    end: i64,
}

struct PictureReadback {
    covered: i64,
    presented: bool,
    last: Option<PresentableTail>,
    drained: bool,
}

impl PictureReadback {
    fn new(target: i64) -> Self {
        Self { covered: target, presented: false, last: None, drained: false }
    }

    fn observe(&mut self, (pts, end): (i64, i64), frame: &codec::VideoFrame)
        -> Result<(), String>
    {
        if pts < 0 || end <= pts { return Ok(()); }
        // The sample index validates the interval, not the existence or
        // ordering of a picture. Those come from the actual RGBA output.
        if frame.pts_us != Some(pts) {
            return Err("Decoded picture does not match the verified sample timeline".into());
        }
        picture_dimensions(frame)?;
        // Choose in presentation time, independent of AU/decode order.
        if self.last.is_none_or(|last| last.pts < pts) {
            self.last = Some(PresentableTail { pts, end });
        }
        Ok(())
    }

    fn tail(&self, start: usize, plan: Option<TailPlan>) -> Option<PresentableTail> {
        let last = self.last?;
        (self.drained && (start == 0 || plan.is_some_and(|plan|
            start == plan.start && last.pts >= plan.prefix_end))).then_some(last)
    }
}

fn decode_video_epoch(
    sh: &Shared, epoch: u64, t: &Track, b: &dyn PacketRead, spans: &[(i64,i64)],
    target: i64, start: usize, selection: Option<crate::native_file::SelectionBounds>,
    dec: &mut codec::Decoder,
) -> Result<PictureReadback,String> {
    let mut read = PictureReadback::new(target);
    let mut previous_pts = None;
    let drained = run_epoch_from(sh,epoch,t,b,start,dec,|f| match f {
        codec::Frame::Video(v) => {
            let source_pts = v.pts_us.ok_or("Decoded local picture has no presentation timestamp")?;
            let i = spans.binary_search_by_key(&source_pts, |s| s.0)
                .map_err(|_| "Decoded picture does not match the verified sample timeline")?;
            if selection.is_some_and(|bounds| source_pts >= bounds.end_us) { return Ok(false); }
            if selection.is_none() { read.observe(spans[i], &v)?; }
            let Some(presentation) = clipped_picture_span(spans[i],target,selection) else { return Ok(true); };
            if previous_pts.is_some_and(|p| p >= presentation.0) {
                return Err("Decoded local picture timeline is not in presentation order".into());
            }
            // Metadata coverage alone is insufficient: every actually
            // decoded picture must cover the next selected instant.
            if selection.is_some() && presentation.0 != read.covered {
                return Err("Decoded picture gap in authorized selection".into());
            }
            picture(sh, epoch, presentation, v)?;
            read.covered = presentation.1;
            read.presented = true;
            previous_pts = Some(presentation.0);
            Ok(!selection.is_some_and(|bounds| read.covered == bounds.end_us))
        }
        _=>Err("Unexpected local audio in video track".into()),
    })?;
    read.drained = drained;
    Ok(read)
}

// Only a fully drained, bounded video suffix with a positive decoded picture
// interval can turn a requested tail-gap seek into a position at the real PTS.
// Retire old PCM and decode state; always decode that frame again in the new
// epoch, from the same verified predecessor, rather than carrying old pixels.
fn apply_presentable_tail(
    sh: &Shared, epoch: u64, target: i64, tail: PresentableTail, recover: bool,
) -> Result<Option<u64>, String> {
    let PresentableTail { pts, end } = tail;
    if pts < 0 || end <= pts || sh.local.as_ref().and_then(|c| c.selection_bounds()).is_some() {
        return Ok(None);
    }
    let mut st = sh.lock();
    if st.epoch != epoch || !current(sh, epoch) || (st.target * 1e6).round() as i64 != target {
        return Ok(None);
    }
    let end_seconds = end as f64 / 1e6;
    if end_seconds > st.duration || !st.duration.is_finite() { return Ok(None); }
    if st.has_frame {
        // This is a decoded video limit, never an audio/container clock and
        // never a synthetic EOF presentation. Normal clock/paint still apply.
        st.local_seek_end = Some(end_seconds);
        return Ok(None);
    }
    if !recover || target < end { return Ok(None); }
    if st.epoch == u64::MAX {return Err("Local decode epoch exhausted".into());}
    st.local_seek_end = Some(end_seconds);
    let confirmed = pts as f64 / 1e6;
    st.restart(confirmed);
    // St::restart's streaming preroll clamp is not valid for this local PTS.
    st.target = confirmed;
    st.clock = confirmed;
    let next = st.epoch;
    sh.epoch.store(next, std::sync::atomic::Ordering::Release);
    drop(st);
    sh.notify();
    sh.repaint();
    Ok(Some(next))
}

// Read the source-local bound only against the submitted frame's live
// picture generation. Worker evidence alone must not issue a UI receipt.
impl crate::Player {
    pub fn local_presentable_end(&self, frame: &crate::LocalDecodedFrame) -> Option<f64> {
        let control = self.sh.local.as_ref()?;
        if control.selection_bounds().is_some() || self.local_decoded_frame().as_ref() != Some(frame) {
            return None;
        }
        let st = self.sh.lock();
        if self.sh.stopped() || st.epoch != frame.decode_epoch || !control.painted(frame.decode_epoch) { return None; }
        st.local_seek_end
    }
}

// Applying an error is a publication, just like queuing a decoded frame.
// Holding the seek mutex while checking and publishing prevents a codec
// call that finished after retirement from stopping the successor epoch.
fn decode_epoch_result<T>(sh: &Shared, epoch: u64, result: Result<T, String>) -> Result<Option<T>, String> {
    let mut st = sh.lock();
    if st.epoch != epoch || !current(sh, epoch) { return Ok(None); }
    let error = match result {
        Ok(value) => return Ok(Some(value)),
        Err(error) => error,
    };
    st.error.get_or_insert_with(|| error.clone());
    sh.stop.store(true, std::sync::atomic::Ordering::Release);
    drop(st);
    tracing::warn!("managed local video decode failed");
    if let Some(control) = &sh.local { control.signal_cancel(); }
    sh.notify();
    sh.repaint();
    Err(error)
}

fn video(sh:&Shared,t:&Track,b:&dyn PacketRead,spans:&[(i64,i64)],
    indexed_tail: Option<IndexedTail>)->Result<(),String>{
    let mut dec=codec::Decoder::h264().map_err(|e|e.to_string())?;
    let selection = sh.local.as_ref().and_then(|c| c.selection_bounds());
    let mut cached_tail = None;
    let mut retry = None;
    while !sh.stopped(){
        let (epoch,target)={
            let st=sh.lock();
            (st.epoch,(st.target*1e6).round() as i64)
        };
        // The first seek into the indexed final interval starts from its
        // actual decode predecessor. No second table scan or speculative
        // empty decode-and-restart is needed. This is a normal keyframe seek,
        // not an extra predecode of the file. Keep the bounded optional suffix
        // recovery for unproved tails/interior requests, as before.
        let indexed_plan = indexed_tail.and_then(|tail| tail.plan_for(target));
        if selection.is_none() && target > 0 && indexed_plan.is_none()
            && !TailPlan::cache_for_epoch(&mut cached_tail, t, spans, || current(sh, epoch)) {
            continue;
        }
        let tail_plan = cached_tail.flatten();
        let plan = indexed_plan.or(tail_plan);
        let retry_start = retry.take().and_then(|(generation, start)| (generation == epoch).then_some(start));
        let planned = indexed_plan.map(|plan| plan.start)
            .or_else(|| tail_plan.and_then(|plan| plan.start_for(target)));
        let start = if let Some(bounds) = selection {
            let selected = selection_seek_start(t, spans, target, bounds, || current(sh, epoch))
                .ok_or_else(|| "No indexed picture seek start for authorized selection".to_owned());
            let Some(start) = decode_epoch_result(sh, epoch, selected)? else { continue; };
            start
        } else {
            let Some(start) = retry_start.or(planned)
                .or_else(|| seek_start(t, target, || current(sh, epoch))) else { continue; };
            start
        };
        match codec_epoch_call(sh, epoch, || dec.flush().map_err(|e| e.to_string())) {
            Ok(Some(())) => {}
            Ok(None) => continue,
            Err(error) => {
                let _ = decode_epoch_result::<()>(sh, epoch, Err(error))?;
                continue;
            }
        }
        let decoded = decode_video_epoch(sh,epoch,t,b,spans,target,start,selection,&mut dec);
        let Some(read) = decode_epoch_result(sh, epoch, decoded)? else { continue; };
        if selection.is_none() && let Some(tail) = read.tail(start, plan) {
            let result = apply_presentable_tail(sh, epoch, target, tail,
                !read.presented && planned.is_some() && retry_start.is_none());
            // Only the successful tail transition may intentionally advance
            // its own epoch. Its decode predecessor is bound to that new
            // epoch, never to a later user seek.
            match result {
                Ok(Some(next)) => {
                    if current(sh, next) { retry = Some((next, start)); }
                    continue;
                }
                other => {
                    if decode_epoch_result(sh, epoch, other)?.is_none() { continue; }
                }
            }
        }
        if current(sh,epoch) {
            if selection.is_some_and(|bounds| read.covered != bounds.end_us) {
                let _ = decode_epoch_result::<()>(sh, epoch,
                    Err("Decoded selection ended before verified picture coverage".into()))?;
                continue;
            }
            let mut st=sh.lock();
            if st.epoch != epoch || !current(sh, epoch) { continue; }
            st.video_eos=true;
            drop(st);sh.notify();sh.repaint();epoch_end(sh,epoch);
        }
    }
    Ok(())
}

/// Each decoder lives wholly on its own worker. Scope joins all PCM work
/// before the reader's terminal receipt can become available.
pub(crate) fn play_verified(sh:&Arc<Shared>,movie:&mp4::Movie,bytes:&dyn PacketRead,
    spans: &[(i64,i64)], indexed_tail: Option<IndexedTail>)->Result<(),String>{
    let t=movie.video().ok_or("Missing local video")?;
    let selection = sh.local.as_ref().ok_or("Missing local playback authorization")?.selection_bounds();
    // load_file has already validated any managed selection before publishing
    // ready; consume that same immutable timeline, do not scan it again.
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
        let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||video(sh,t,bytes,spans,
            indexed_tail.filter(|_| selection.is_none()))))
            .unwrap_or_else(|_|Err("Local picture worker stopped unexpectedly".into()));
        if let Err(e)=&result {if !sh.stopped(){sh.fail(e.as_str());}}
        if let Some(h)=aud {h.join().map_err(|_|"Could not join local audio")??;}
        result
    })
}

#[cfg(target_os="linux")]
fn audio(sh:&Shared,t:&Track,b:&dyn PacketRead)->Result<(),String>{
    let Codec::Aac{config,..}=&t.codec else{return Err("Unsupported local audio".into());};
    let mut dec=codec::Decoder::aac(config).map_err(|e|e.to_string())?;
    // A failed stop/reset of a retired PCM sink is a device-path failure,
    // not a picture failure in the newer epoch. Never start another sink
    // on this worker after that failure; explicitly run later epochs silent.
    let mut sink_usable = true;
    while !sh.stopped(){
        let selection = sh.local.as_ref().and_then(|c| c.selection_bounds());
        let (epoch,target)={let st=sh.lock();(st.epoch,(st.target*1e6).round() as i64)};
        if !sink_usable {
            if selection.is_some() { selection_silent(sh, epoch, true); }
            else { ordinary_silent(sh, epoch); }
            epoch_end(sh, epoch);
            continue;
        }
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
        match codec_epoch_call(sh, epoch, || dec.flush().map_err(|e|e.to_string())) {
            Ok(Some(())) => {}
            Ok(None) => continue,
            Err(error) => {
                if selection.is_some() {
                    selection_silent(sh, epoch, true);
                    epoch_end(sh, epoch);
                } else {
                    let _ = decode_epoch_result::<()>(sh, epoch, Err(error))?;
                }
                continue;
            }
        }
        let mut sink=Pcm::new(target,selection);
        let result=run_epoch(sh,epoch,t,b,target,&mut dec,|f|match f {
            codec::Frame::Audio(f)=>sink.write_frame(sh,epoch,f),
            _=>Err("Unexpected local picture in audio track".into()),
        });
        let result=result.and_then(|_|sink.drain(sh,epoch));
        // Always stop, flush and drop this sink before any new epoch can
        // create another one or the joined worker can release its lease.
        let cleared=sink.clear_sink();
        if cleared.is_err() { sink_usable = false; }
        if !current(sh,epoch) {
            // Do not attach retired cleanup/error receipts to a new epoch.
            // If the actual sink could not be cleared, the next iteration
            // observes its own epoch and publishes the silent fallback.
            continue;
        }
        let result=result.and(cleared);
        if selection.is_some() {
            // A valid audio track may have no complete samples in this range.
            selection_silent(sh, epoch, result.is_err() || sink.next==0);
        } else {
            if decode_epoch_result(sh, epoch, result)?.is_none() { continue; }
            // A short audio track must not freeze a longer video.
            ordinary_silent(sh, epoch);
        }
        epoch_end(sh,epoch);
    }
    Ok(())
}

#[cfg(not(target_os="linux"))]
fn audio(_: &Shared,_: &Track,_: &dyn PacketRead)->Result<(),String>{
    Err("Verified local codec is unavailable on this platform".into())
}

// Same-epoch PCM EOF / known-unavailable output continues the video clock
// without inventing audible playback or reporting an old epoch's status.
fn ordinary_silent(sh: &Shared, epoch: u64) {
    let mut st = sh.lock();
    if st.epoch != epoch || !current(sh, epoch) { return; }
    st.audio_eos = true;
    st.audio = crate::Audio::Off;
    st.running = false;
    drop(st);
    sh.notify();
    sh.repaint();
}

fn selection_silent(sh: &Shared, epoch: u64, failed: bool) {
    let Some(control) = &sh.local else { return; };
    let mut st = sh.lock();
    // Do not let a late old worker silently retire the newly granted epoch.
    if st.epoch != epoch || !current(sh, epoch) { return; }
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

pub(crate) const SELECTION_PCM_RATE: u32 = 48_000;
pub(crate) const SELECTION_PCM_CHANNELS: u16 = 2;
const PCM_RATE: i128 = SELECTION_PCM_RATE as i128;
const MICROS: i128 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PcmSlice {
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

fn selection_pcm_window(
    bounds: crate::native_file::SelectionBounds,
    pts_us: i64,
    frames: i128,
) -> Option<(i128, i128, i128)> {
    if frames <= 0 { return None; }
    let a = (i128::from(bounds.start_us) - i128::from(pts_us)) * PCM_RATE;
    let b = (i128::from(bounds.end_us) - i128::from(pts_us)) * PCM_RATE;
    let begin = ceil_div(a, MICROS).clamp(0, frames);
    let end = b.div_euclid(MICROS).clamp(0, frames);
    let first = ceil_div(begin * MICROS - a, MICROS).max(0);
    let limit = i128::from(selection_sample_limit(bounds)?);
    let len = (end - begin).min(limit - first);
    (len > 0).then_some((begin, len, first))
}

pub(crate) fn selection_pcm_overlaps_whole_sample(
    bounds: crate::native_file::SelectionBounds,
    pts_us: i64,
    frames: i128,
) -> bool {
    selection_pcm_window(bounds, pts_us, frames).is_some()
}

/// Exact rational time, without floating point/nearest-rounding permission.
/// Admit the whole [sample onset, next onset) inside [a,b), then round its
/// output-grid destination UP and cap again so queued frames cannot straddle b.
pub(crate) fn selection_pcm_slice(bounds: crate::native_file::SelectionBounds, pts_us: i64, frames: usize) -> Option<PcmSlice> {
    let n = i128::try_from(frames).ok()?;
    let (begin, len, first) = selection_pcm_window(bounds, pts_us, n)?;
    Some(PcmSlice { begin: usize::try_from(begin).ok()?,
        end: usize::try_from(begin + len).ok()?, first: i64::try_from(first).ok()? })
}

pub(crate) fn pcm_shape_valid(rate:u32,channels:u32,scalar_count:usize,finite:bool)->bool {
    rate==SELECTION_PCM_RATE && channels==u32::from(SELECTION_PCM_CHANNELS)
        && scalar_count%2==0 && scalar_count<=2*SELECTION_PCM_RATE as usize && finite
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

// The sink may already have been taken by ready() while cancelling a
// selection. A later empty cleanup is not evidence that its stop/flush
// succeeded. Keep the first failure until the outer worker retires the device
// path; always drop the old sink before that worker can create another one.
#[cfg(any(test, target_os="linux"))]
#[derive(Default)]
struct SinkRetirement {
    failure: Option<String>,
}

#[cfg(any(test, target_os="linux"))]
impl SinkRetirement {
    fn clear<T>(
        &mut self, slot: &mut Option<T>,
        stop: impl FnOnce(&mut T) -> Result<(), String>,
        reset: impl FnOnce(&mut T) -> Result<(), String>,
    ) -> Result<(), String> {
        if let Some(mut out) = slot.take() {
            let stopped = stop(&mut out);
            let reset = reset(&mut out); // still attempt flush when stop fails
            if let Err(error) = stopped.and(reset) {
                self.failure.get_or_insert(error);
            }
            // Do not let a failed stream survive to a successor epoch.
            drop(out);
        }
        self.failure.clone().map_or(Ok(()), Err)
    }
}

// Volume preparation and native start are separate operations: start can
// release buffered PCM. Never enter it on a retired seek, or report a
// successful start that returned after its epoch was replaced.
#[cfg(any(test, target_os="linux"))]
fn activate_pcm<S>(sink: &mut S, live: impl Fn(&S) -> bool,
    volume: impl FnOnce(&mut S) -> Result<(), String>,
    start: impl FnOnce(&mut S) -> Result<(), String>) -> Result<bool, String> {
    if !live(sink) { return Ok(false); }
    volume(sink)?;
    if !live(sink) { return Ok(false); }
    start(sink)?;
    Ok(live(sink))
}

#[cfg(target_os="linux")]
struct Pcm {
    base:i64,
    next:i64, // frame index relative to seek time, at the output sample rate
    out:Option<crate::pulse::Output>,
    retirement: SinkRetirement,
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
        Self {base,next:0,out:None,retirement:SinkRetirement::default(),started:false,
            selection,limit:selection.and_then(selection_sample_limit)}
    }

    fn allowed(&self, sh: &Shared, epoch: u64) -> bool {
        current(sh,epoch) && (self.selection.is_none() || self.limit.is_some()
            && sh.local.as_ref().is_some_and(|c|c.selection_audio_permitted(epoch,self.base)))
    }

    fn clear_sink(&mut self) -> Result<(),String> {
        self.started=false;
        self.retirement.clear(&mut self.out, crate::pulse::Output::stop, crate::pulse::Output::reset_checked)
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
            if self.out.is_none() {
                self.out = Some(crate::pulse::Output::new(48000, 2)?);
                // Opening the device may have spanned a seek, pause, changed
                // gain, or loss of the painted viewport. Reread all gates.
                continue;
            }
            return activate_pcm(self, |s| s.allowed(sh, epoch),
                |s| s.out.as_mut().ok_or("No local PCM output")?.set_volume(volume),
                |s| {
                    if !s.started {
                        s.out.as_mut().ok_or("No local PCM output")?.start()?;
                        s.started = true;
                    }
                    Ok(())
                });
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
    fn w52_retired_pcm_activation_never_releases_held_samples_after_seek() {
        use std::cell::Cell;
        let epoch = Cell::new(1);
        let mut sent = Vec::new();
        assert!(!activate_pcm(&mut sent, |_| epoch.get() == 1, |_| {
            epoch.set(2); // seek to beginning
            epoch.set(3); // return to identical time in another epoch
            Ok(())
        }, |s| { s.push(1); Ok(()) }).unwrap());
        assert!(sent.is_empty());
        assert!(!activate_pcm(&mut sent, |_| epoch.get() == 2,
            |_| panic!("retired epoch cannot set volume"), |_| panic!("cannot start")).unwrap());
        assert!(!activate_pcm(&mut sent, |_| epoch.get() == 3, |_| Ok(()),
            |s| { s.push(3); epoch.set(4); Ok(()) }).unwrap()); // start already in flight
        assert!(activate_pcm(&mut sent, |_| epoch.get() == 4, |_| Ok(()),
            |s| { s.push(4); Ok(()) }).unwrap());
        assert_eq!(sent, [3, 4]); // never pretend a submitted native call can be undone
    }

    #[test]
    fn w52_pcm_retirement_failure_survives_early_clear_and_empty_outer_cleanup() {
        use std::cell::Cell;
        struct Fake<'a>(&'a Cell<usize>);
        impl Drop for Fake<'_> {
            fn drop(&mut self) { self.0.set(self.0.get() + 1); }
        }
        for (stop_ok, reset_ok) in [(true, true), (false, true), (true, false), (false, false)] {
            let dropped = Cell::new(0);
            let stopped = Cell::new(false);
            let reset = Cell::new(false);
            let mut slot = Some(Fake(&dropped));
            let mut retirement = SinkRetirement::default();
            // Model ready() clearing on a revoked selection, including a
            // seek that happens before the outer worker receives this result.
            let early = retirement.clear(&mut slot, |_| {
                stopped.set(true);
                if stop_ok { Ok(()) } else { Err("old stop failed".into()) }
            }, |_| {
                reset.set(true);
                if reset_ok { Ok(()) } else {
                    Err("audio output flush failed (PulseAudio error 29)".into())
                }
            });
            assert!(stopped.get() && reset.get());
            assert!(slot.is_none() && dropped.get() == 1);
            assert_eq!(early.is_ok(), stop_ok && reset_ok);
            let expected_error = if !stop_ok {
                Some("old stop failed")
            } else if !reset_ok {
                Some("audio output flush failed (PulseAudio error 29)")
            } else {
                None
            };
            assert_eq!(early.as_ref().err().map(String::as_str), expected_error);
            let outer = retirement.clear(&mut slot,
                |_| panic!("cleared sink cannot be stopped again"),
                |_| panic!("cleared sink cannot be reset again"));
            assert_eq!(outer, early, "empty outer cleanup must not erase old failure");
            assert_eq!(outer.is_ok(), stop_ok && reset_ok);
            assert_eq!(dropped.get(), 1);
            // This is exactly the outer worker's sticky sink_usable fence.
            let mut sink_usable = true;
            if outer.is_err() { sink_usable = false; }
            assert_eq!(sink_usable, stop_ok && reset_ok);
        }
    }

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
