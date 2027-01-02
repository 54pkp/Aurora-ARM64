// SPDX-License-Identifier: MIT
//! Single-slot reference from one verified clock-capable output. Never use
//! pw-cat stdin writes, a mixer Pull, a graph snapshot or a system sink tap
//! as a presentation receipt. Ordinary pw-cat has no clocked producer; the optional native call output does.
#![allow(dead_code)] // Also built when an SDK provider is unavailable.
use super::PcmTime;
use crate::codec::FRAME;
use crate::engine::{Presentation, PresentedReference, PresentedScope};
use crate::input_processing::PLAYED_WINDOW;
use std::sync::{Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};
use std::time::Duration;

const CLOCK_SKEW:Duration=Duration::from_millis(5);
const MAX_RECEIPT_AGE:Duration=Duration::from_millis(100);
const MAX_CAPTURE_AGE:Duration=Duration::from_millis(60);
const WINDOW_LENGTH:Duration=Duration::from_nanos(PLAYED_WINDOW as u64*1_000_000_000/48_000);
fn elapsed(later:PcmTime,earlier:PcmTime)->Option<Duration>{
    let a=later.monotonic.checked_duration_since(earlier.monotonic)?;
    let b=later.wall.duration_since(earlier.wall).ok()?;
    (a.abs_diff(b)<CLOCK_SKEW).then_some(a)
}
#[derive(Clone,Copy)]
pub(crate) struct WindowTicket {
    origin:PresentedScope,
    epoch:u64,
    opened:PcmTime,
}
impl WindowTicket {
    pub(crate) fn same_scope(self, other: Self) -> bool {
        self.origin == other.origin && self.epoch == other.epoch
    }
}

/// Construct ONLY from this exact stream's accepted frames and validated
/// 48 kHz playback clock: [first_sample, first_sample+PLAYED_WINDOW) is a
/// contiguous post-fader mono block. Times are mapped presentation times,
/// NOT pipe-write or network-receipt times; observation is the clock receipt.
#[derive(Clone,Copy)]
pub(crate) struct ClockedWindow {
    pub(crate) first_sample:u64,
    pub(crate) started:PcmTime,
    pub(crate) ended:PcmTime,
    pub(crate) observed:PcmTime,
}
struct Slot {
    epoch:u64,
    origin:Option<PresentedScope>,
    sequence:u64,
    last:Option<(u64,PcmTime)>,
    receipt:Option<Presentation>,
    consumed:Option<u64>,
    pcm:[f32;PLAYED_WINDOW],
}
impl Slot {
    fn clear(&mut self) { self.receipt=None;self.pcm.fill(0.0); }
    fn reset(&mut self, epoch:u64) {
        self.clear();self.origin=None;self.last=None;self.consumed=None;self.epoch=epoch;
        // The sequence never restarts, even after same-scope discard.
    }
}

/// At most one complete window; try_lock only. Retire/discard invalidate
/// admission atomically even if a concurrent holder owns its scratch.
pub(crate) struct PresentedQueue {
    attached:AtomicBool,
    closed:AtomicBool,
    epoch:AtomicU64,
    slot:Mutex<Slot>,
}
impl PresentedQueue {
    pub(crate) fn new()->Self{
        Self{attached:AtomicBool::new(false),closed:AtomicBool::new(false),epoch:AtomicU64::new(1),
            slot:Mutex::new(Slot{epoch:1,origin:None,sequence:0,last:None,receipt:None,consumed:None,pcm:[0.0;PLAYED_WINDOW]})}
    }
    /// No reuse across replacement streams.
    pub(crate) fn attach_once(&self)->bool {
        !self.closed.load(Ordering::Acquire) && !self.attached.swap(true,Ordering::AcqRel)
            && !self.closed.load(Ordering::Acquire)
    }
    fn bump(&self)->Option<u64>{
        match self.epoch.fetch_update(Ordering::AcqRel,Ordering::Acquire,|e|e.checked_add(1)) {
            Ok(old)=>old.checked_add(1),Err(_)=>{self.closed.store(true,Ordering::Release);None}
        }
    }
    /// A bad clock on the currently armed ticket invalidates that ticket,
    /// never a newer origin installed after it.
    pub(crate) fn discard_ticket(&self,ticket:WindowTicket) { self.cut_ticket(ticket.epoch); }
    fn cut_ticket(&self,epoch:u64) {
        let Some(next)=epoch.checked_add(1) else {self.closed.store(true,Ordering::Release);return;};
        if self.epoch.compare_exchange(epoch,next,Ordering::AcqRel,Ordering::Acquire).is_ok() {
            self.clear_before(next);
        }
    }
    fn cut_locked(&self,slot:&mut Slot,epoch:u64) {
        let Some(next)=epoch.checked_add(1) else {
            self.closed.store(true,Ordering::Release);slot.clear();return;
        };
        if self.epoch.compare_exchange(epoch,next,Ordering::AcqRel,Ordering::Acquire).is_ok() {
            if slot.epoch<next { slot.reset(next); }
        } else {
            let _=self.sync(slot);
        }
    }
    // An arm can finish between atomic invalidation and this best-effort
    // wipe. Never clear a later activation or move its observed epoch back.
    fn clear_before(&self,next:u64) {
        if let Ok(mut s)=self.slot.try_lock() && s.epoch<next { s.reset(next); }
    }
    fn current(&self,epoch:u64)->bool {
        self.attached.load(Ordering::Acquire) && !self.closed.load(Ordering::Acquire)
            && self.epoch.load(Ordering::Acquire)==epoch
    }
    fn sync(&self,slot:&mut Slot)->bool {
        let epoch=self.epoch.load(Ordering::Acquire);
        if slot.epoch!=epoch {slot.reset(epoch);}
        if !self.current(epoch) {slot.clear();return false;}
        true
    }
    /// Before collecting the entire window, never retrospective labeling.
    /// This local timestamp is only a lower bound, NOT presentation proof.
    pub(crate) fn begin_window(&self)->Option<WindowTicket>{self.begin_at(PcmTime::now())}
    fn begin_at(&self,opened:PcmTime)->Option<WindowTicket>{
        let mut s=self.slot.try_lock().ok()?;
        if !self.sync(&mut s){return None;}
        let ticket=WindowTicket{origin:s.origin?,epoch:s.epoch,opened};
        self.current(ticket.epoch).then_some(ticket)
    }
    /// Only a verified same-stream accepted-buffer + clock adapter may call
    /// this. No allocation/wait, no partial block or scope relabel at read.
    pub(crate) fn publish_clocked(&self,ticket:WindowTicket,window:ClockedWindow,
        pcm:&[f32;PLAYED_WINDOW])->bool {
        if !self.current(ticket.epoch) {return false;}
        if window.first_sample.checked_add(PLAYED_WINDOW as u64).is_none()
            || elapsed(window.started,ticket.opened).is_none()
            || !elapsed(window.ended,window.started).is_some_and(|d|d.abs_diff(WINDOW_LENGTH)<Duration::from_millis(1))
            || !elapsed(window.observed,window.ended).is_some_and(|d|d<MAX_RECEIPT_AGE)
            || !pcm.iter().all(|v|v.is_finite() && v.abs()<=1.0) {
            self.cut_ticket(ticket.epoch);return false;
        }
        let Ok(mut s)=self.slot.try_lock() else {
            // History will abandon this failed publication. Cut its epoch
            // before returning, so a capture between here and the outer
            // cleanup cannot consume (or validate) the previous buffer.
            // The CAS and best-effort wipe never block or cut a newer scope.
            self.cut_ticket(ticket.epoch);
            return false;
        };
        if !self.sync(&mut s) || ticket.epoch!=s.epoch || s.origin!=Some(ticket.origin) {return false;}
        let step=if let Some((last,ended))=s.last {
            let Some(delta)=window.first_sample.checked_sub(last) else{self.cut_locked(&mut s,ticket.epoch);return false;};
            if delta==0 {return false;}
            if delta%(FRAME as u64)!=0 {self.cut_locked(&mut s,ticket.epoch);return false;}
            // Missing blocks advance the sequence by their actual position gap.
            let Some(dt)=elapsed(window.ended,ended) else{self.cut_locked(&mut s,ticket.epoch);return false;};
            let Some(ns)=delta.checked_mul(1_000_000_000) else{self.cut_locked(&mut s,ticket.epoch);return false;};
            if dt.abs_diff(Duration::from_nanos(ns/48_000))>=Duration::from_millis(2) {
                self.cut_locked(&mut s,ticket.epoch);return false;
            }
            delta/FRAME as u64
        }else{2}; // First receipt after a cutoff is discontinuous.
        let Some(seq)=s.sequence.checked_add(step) else {self.closed.store(true,Ordering::Release);s.clear();return false;};
        s.sequence=seq;s.last=Some((window.first_sample,window.ended));
        s.pcm.copy_from_slice(pcm);
        s.receipt=Some(Presentation{origin:ticket.origin,sequence:seq,window_ended:window.ended});
        if !self.current(ticket.epoch) {s.clear();return false;}
        true
    }
}
impl PresentedReference for PresentedQueue {
    fn arm_scope(&self, origin:PresentedScope)->bool {
        let Ok(mut s)=self.slot.try_lock() else{return false;};
        if !self.sync(&mut s){return false;}
        if s.origin!=Some(origin) {
            // A cutoff racing an old arm must win; do not jump over it.
            let Some(epoch)=s.epoch.checked_add(1) else {self.closed.store(true,Ordering::Release);s.clear();return false;};
            if self.epoch.compare_exchange(s.epoch,epoch,Ordering::AcqRel,Ordering::Acquire).is_err(){
                s.clear();return false;
            }
            s.reset(epoch);s.origin=Some(origin);
        }
        if !self.current(s.epoch){s.clear();return false;}
        // Age out a forgotten block on the ordinary control tick even if
        // no capture asks for it. This local time is only an expiry check.
        if s.receipt.is_some_and(|r| !elapsed(PcmTime::now(),r.window_ended)
            .is_some_and(|d|d<MAX_RECEIPT_AGE)){s.clear();}
        true
    }
    fn discard(&self) {
        if let Some(next)=self.bump() { self.clear_before(next); }
        else if let Ok(mut s)=self.slot.try_lock() { s.clear();s.origin=None; }
    }
    fn retire_source(&self) {self.closed.store(true,Ordering::Release);self.discard();}
    fn receipt_current(&self,origin:PresentedScope,sequence:u64)->bool{
        let Ok(mut s)=self.slot.try_lock() else{return false;};
        self.sync(&mut s) && s.origin==Some(origin) && s.consumed==Some(sequence)
            && self.current(s.epoch)
    }
    fn try_copy(&self,origin:PresentedScope,captured:PcmTime,into:&mut [f32;PLAYED_WINDOW])->Option<Presentation>{
        let mut s=self.slot.try_lock().ok()?;
        if !self.sync(&mut s) || s.origin!=Some(origin){return None;}
        let r=s.receipt?;
        // The capture callback resolves the *current* output, even when its
        // PCM was acquired just before that output's first presentation. It
        // cannot use that window, but neither should it consume or erase it.
        // Only tolerate a bounded, ordered lead on both clocks; a clock jump
        // or expired reference still scrubs the slot below.
        if r.origin==origin && captured.monotonic < r.window_ended.monotonic
            && elapsed(r.window_ended,captured).is_some_and(|d|d<MAX_CAPTURE_AGE) {
            return None;
        }
        if r.origin!=origin || !elapsed(captured,r.window_ended).is_some_and(|d|d<MAX_CAPTURE_AGE){
            s.clear();return None;
        }
        into.copy_from_slice(&s.pcm);
        s.clear(); // consumed, never peek/replay
        s.consumed=Some(r.sequence);
        if !self.current(s.epoch) {s.consumed=None;into.fill(f32::NAN);return None;}
        Some(r)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine::InputCaptureContext,ptt::{PadCall,PadTarget}};
    fn scope(epoch:u64)->PresentedScope {
        PresentedScope{capture:InputCaptureContext{call:PadCall{owner:1,epoch:2,generation:3,target:PadTarget::Friend(4)},
            setup:5,settings_revision:6,capture_revision:7},permission:8,key_epoch:9,input_device:(10,11),
            output_device:(12,11),output_generation:13,receive_revision:epoch,tap_generation:15,selection:16}
    }
    fn at(base:PcmTime,delta:Duration)->PcmTime{
        PcmTime{monotonic:base.monotonic+delta,wall:base.wall+delta}
    }
    fn window(base:PcmTime,first:u64,offset:Duration)->ClockedWindow{
        let started=at(base,offset);let ended=at(started,WINDOW_LENGTH);
        ClockedWindow{first_sample:first,started,ended,observed:at(ended,Duration::from_millis(1))}
    }
    #[test]
    fn w52_m26a_late_discard_cleanup_preserves_rearmed_receipt() {
        let q=PresentedQueue::new();
        let old=scope(14);
        let new=scope(15);
        assert!(q.attach_once() && q.arm_scope(old));
        let stale=q.begin_window().unwrap();
        // Invalidation succeeded but its nonblocking slot cleanup was delayed.
        let delayed=q.bump().unwrap();
        assert!(q.arm_scope(new));
        let current=q.begin_window().unwrap();
        let now=PcmTime::now();
        let win=window(now,0,Duration::ZERO);
        let pcm=[-0.125;PLAYED_WINDOW];
        assert!(q.publish_clocked(current,win,&pcm));
        q.clear_before(delayed);
        q.discard_ticket(stale);
        assert!(q.begin_window().unwrap().same_scope(current));
        let mut out=[f32::NAN;PLAYED_WINDOW];
        assert!(q.try_copy(old,win.observed,&mut out).is_none());
        assert!(q.try_copy(new,win.observed,&mut out).is_some());
        assert_eq!(out,pcm);
        q.discard_ticket(current);
        assert!(q.begin_window().is_none());
    }
    #[test]
    fn w52_clocked_reference_consumes_exact_current_contiguous_window_once() {
        let q=PresentedQueue::new();let base=PcmTime::now();let s=scope(14);
        assert!(!q.arm_scope(s));assert!(q.attach_once());assert!(!q.attach_once());assert!(q.arm_scope(s));
        let ticket=q.begin_at(base).unwrap();let a=window(base,100,Duration::ZERO);
        let pcm=[0.25;PLAYED_WINDOW];assert!(q.publish_clocked(ticket,a,&pcm));
        let mut out=[f32::NAN;PLAYED_WINDOW];
        assert!(q.try_copy(scope(99),a.observed,&mut out).is_none());
        let r=q.try_copy(s,a.observed,&mut out).unwrap();assert_eq!(out,pcm);assert_eq!(r.origin,s);
        assert!(q.receipt_current(s,r.sequence));
        assert!(q.try_copy(s,a.observed,&mut out).is_none());assert!(!q.publish_clocked(ticket,a,&pcm));
        let b=window(base,100+FRAME as u64,Duration::from_millis(20));
        assert!(q.publish_clocked(ticket,b,&pcm));
        assert_eq!(q.try_copy(s,b.observed,&mut out).unwrap().sequence,r.sequence+1);
        let skipped=window(base,100+3*FRAME as u64,Duration::from_millis(60));
        assert!(q.publish_clocked(ticket,skipped,&pcm));
        let last=q.try_copy(s,skipped.observed,&mut out).unwrap();
        assert_eq!(last.sequence,r.sequence+3);
        assert!(!q.receipt_current(s,r.sequence));assert!(q.receipt_current(s,last.sequence));
        q.discard();
        assert!(!q.receipt_current(s,last.sequence));
    }
    #[test]
    fn w52_clocked_reference_rejects_stale_clock_scope_replay_and_contention() {
        let q=PresentedQueue::new();assert!(q.attach_once());let s=scope(14);assert!(q.arm_scope(s));
        let base=PcmTime::now();let t=q.begin_at(base).unwrap();let a=window(base,100,Duration::ZERO);
        let pcm=[0.1;PLAYED_WINDOW];let mut out=[f32::NAN;PLAYED_WINDOW];
        let mut invalid=a;invalid.ended.wall=invalid.ended.wall+Duration::from_secs(1);
        assert!(!q.publish_clocked(t,invalid,&pcm));assert!(!q.publish_clocked(t,a,&pcm));
        assert!(q.arm_scope(s));let t=q.begin_at(base).unwrap();
        assert!(!q.publish_clocked(t,a,&[f32::NAN;PLAYED_WINDOW]));
        assert!(q.arm_scope(s));let t=q.begin_at(base).unwrap();
        let mut future=a;future.observed=base;assert!(!q.publish_clocked(t,future,&pcm));
        assert!(q.arm_scope(s));let t=q.begin_at(base).unwrap();
        assert!(q.publish_clocked(t,a,&pcm));assert!(q.try_copy(s,at(a.ended,MAX_CAPTURE_AGE),&mut out).is_none());
        let held=q.slot.lock().unwrap();q.discard();
        assert!(q.try_copy(s,a.observed,&mut out).is_none());assert!(!q.publish_clocked(t,a,&pcm));
        drop(held);assert!(q.arm_scope(s));assert!(!q.publish_clocked(t,a,&pcm));
        let next=q.begin_at(base).unwrap();let newer=window(base,1000,Duration::from_millis(80));
        assert!(q.publish_clocked(next,newer,&pcm));q.discard();assert!(q.try_copy(s,newer.observed,&mut out).is_none());
        assert!(q.arm_scope(scope(15)));assert!(q.arm_scope(s));assert!(!q.publish_clocked(next,newer,&pcm));
        q.retire_source();assert!(!q.arm_scope(s));assert!(!q.attach_once());assert!(q.begin_at(base).is_none());
    }
    #[test]
    fn w52_m28c_locked_discontinuity_scrubs_slot_immediately_and_isolates_replacement() {
        for bad_stride in [true, false] {
            let old = PresentedQueue::new();
            assert!(old.attach_once());
            let s = scope(14);
            assert!(old.arm_scope(s));
            let base = PcmTime::now();
            let ticket = old.begin_at(base).unwrap();
            let first = window(base, 0, Duration::ZERO);
            let pcm = [0.375; PLAYED_WINDOW];
            assert!(old.publish_clocked(ticket, first, &pcm));
            // A misaligned sample stride or rate/delay jump while publishing
            // must scrub the buffered PCM inside the same lock acquisition.
            let bad = if bad_stride {
                window(base, FRAME as u64 / 2, Duration::from_millis(10))
            } else {
                window(base, FRAME as u64, Duration::from_millis(25))
            };
            assert!(!old.publish_clocked(ticket, bad, &pcm));
            {
                let slot = old.slot.lock().unwrap();
                assert!(slot.receipt.is_none() && slot.origin.is_none());
                assert!(slot.pcm.iter().all(|&v| v == 0.0));
            }
            let mut out = [f32::NAN; PLAYED_WINDOW];
            assert!(old.try_copy(s, first.observed, &mut out).is_none());
            assert!(old.begin_at(base).is_none());

            // A replacement stream's queue is completely independent.
            let fresh = PresentedQueue::new();
            let s2 = scope(15);
            assert!(fresh.attach_once() && fresh.arm_scope(s2));
            let t2 = fresh.begin_at(base).unwrap();
            let muted = [0.0; PLAYED_WINDOW];
            assert!(fresh.publish_clocked(t2, first, &muted));
            old.retire_source();
            assert!(fresh.try_copy(s2, first.observed, &mut out).is_some());
            assert_eq!(out, muted);
        }
    }
    #[test]
    fn w53_m29d_backward_sample_rollback_scrubs_slot_and_rejects_prior_channel_replay() {
        let q = PresentedQueue::new();
        let ch1 = scope(14);
        let ch2 = scope(15);
        assert!(q.attach_once() && q.arm_scope(ch1));
        let base = PcmTime::now();
        let t1 = q.begin_at(base).unwrap();
        let w1 = window(base, 2 * FRAME as u64, Duration::from_millis(40));
        let ch1_pcm = [0.5; PLAYED_WINDOW];
        assert!(q.publish_clocked(t1, w1, &ch1_pcm));

        // Backward sample-position rollback across a drop/reset must scrub the
        // buffered window under the same lock and cut the broken ticket.
        let rolled_back = window(base, FRAME as u64, Duration::from_millis(60));
        assert!(!q.publish_clocked(t1, rolled_back, &ch1_pcm));
        {
            let slot = q.slot.lock().unwrap();
            assert!(slot.receipt.is_none() && slot.origin.is_none() && slot.last.is_none());
            assert!(slot.pcm.iter().all(|&v| v == 0.0));
        }
        let mut out = [f32::NAN; PLAYED_WINDOW];
        assert!(q.try_copy(ch1, w1.observed, &mut out).is_none());
        assert!(q.begin_at(base).is_none());

        // Reconnecting on a new channel scope isolates fresh silent PCM from
        // any delayed publication on the retired ticket.
        assert!(q.arm_scope(ch2));
        let t2 = q.begin_at(base).unwrap();
        assert!(!t1.same_scope(t2));
        let w2 = window(base, 0, Duration::from_millis(80));
        let silent = [0.0; PLAYED_WINDOW];
        assert!(q.publish_clocked(t2, w2, &silent));
        let stale_next = window(base, 3 * FRAME as u64, Duration::from_millis(100));
        assert!(!q.publish_clocked(t1, stale_next, &ch1_pcm));
        let receipt = q.try_copy(ch2, w2.observed, &mut out).unwrap();
        assert_eq!(receipt.origin, ch2);
        assert_eq!(out, silent);
    }

    #[test]
    fn w53_m43h_late_capture_does_not_consume_swapped_or_restored_output() {
        let base = PcmTime::now();
        let mut previous = None;
        // Reopen on another output, then fall back to the original device.
        for (i, serial) in [12, 34, 12].into_iter().enumerate() {
            let mut current = scope(14);
            current.output_device.0 = serial;
            current.output_generation += i as u64;
            let q = PresentedQueue::new();
            assert!(q.attach_once() && q.arm_scope(current));
            let offset = Duration::from_millis(1 + 100 * i as u64);
            let ticket = q.begin_at(at(base, offset)).unwrap();
            // A new stream may begin again at sample zero, including on fallback.
            let first = window(base, 0, offset);
            let pcm = [[0.5, -0.375, 0.125][i]; PLAYED_WINDOW];
            assert!(q.publish_clocked(ticket, first, &pcm));
            let mut out = [f32::NAN; PLAYED_WINDOW];
            if let Some((old_q, old_scope, old_ticket, old_window, old_sequence)) = previous.take() {
                let old_q: PresentedQueue = old_q;
                assert!(!old_q.receipt_current(old_scope, old_sequence));
                assert!(!old_q.publish_clocked(old_ticket, old_window, &pcm));
                assert!(q.try_copy(old_scope, first.observed, &mut out).is_none());
            }
            // The engine looks up the current output when processing a queued
            // capture. Acquisition was before this route's first presentation.
            if i > 0 {
                let early = at(base, offset - Duration::from_millis(1));
                assert!(q.try_copy(current, early, &mut out).is_none());
                assert!(out.iter().all(|s| s.is_nan()));
            }
            let r = q.try_copy(current, first.observed, &mut out)
                .expect("a late capture erased the replacement output's first receipt");
            assert_eq!(r.origin, current);
            assert_eq!(out, pcm);
            assert!(q.receipt_current(current, r.sequence));
            assert!(q.try_copy(current, first.observed, &mut out).is_none());

            let next = window(base, FRAME as u64, offset + Duration::from_millis(20));
            let silence = [0.0; PLAYED_WINDOW];
            assert!(q.publish_clocked(ticket, next, &silence));
            let r2 = q.try_copy(current, next.observed, &mut out).unwrap();
            assert_eq!(r2.sequence, r.sequence + 1);
            assert_eq!(out, silence);
            q.retire_source();
            previous = Some((q, current, ticket, next, r2.sequence));
        }
    }

    #[test]
    fn w53_m43h_invalid_or_expired_capture_still_scrubs_pending_window() {
        let base = PcmTime::now();
        let s = scope(14);
        let w = window(base, 0, Duration::from_millis(5));
        let mut split = base;
        // Monotonic says "before", wall clock says "after". This is not an
        // ordered earlier capture; do not preserve the tap through a clock jump.
        split.wall = w.ended.wall + Duration::from_millis(1);
        let far_early = PcmTime {
            monotonic: w.ended.monotonic - MAX_CAPTURE_AGE,
            wall: w.ended.wall - MAX_CAPTURE_AGE,
        };
        for rejected in [split, at(w.ended, MAX_CAPTURE_AGE), far_early] {
            let q = PresentedQueue::new();
            assert!(q.attach_once() && q.arm_scope(s));
            let ticket = q.begin_at(base).unwrap();
            assert!(q.publish_clocked(ticket, w, &[0.25; PLAYED_WINDOW]));
            let mut out = [f32::NAN; PLAYED_WINDOW];
            assert!(q.try_copy(s, rejected, &mut out).is_none());
            assert!(q.try_copy(s, w.observed, &mut out).is_none());
            assert!(out.iter().all(|v| v.is_nan()));
            let slot = q.slot.lock().unwrap();
            assert!(slot.receipt.is_none() && slot.pcm.iter().all(|&v| v == 0.0));
        }
    }

    #[test]
    fn w53_m52h_failed_new_publication_cuts_prior_unread_buffer_before_return() {
        check_failed_new_publication(false);
    }
    #[test]
    fn w53_m52h_failed_new_publication_retires_consumed_receipt_before_return() {
        check_failed_new_publication(true);
    }
    fn check_failed_new_publication(consumed: bool) {
        {
            let q = PresentedQueue::new();
            let s = scope(14);
            let base = PcmTime::now();
            assert!(q.attach_once() && q.arm_scope(s));
            let old = q.begin_at(base).unwrap();
            let first = window(base, 0, Duration::ZERO);
            let mut out = [f32::NAN; PLAYED_WINDOW];
            assert!(q.publish_clocked(old, first, &[0.5; PLAYED_WINDOW]));
            let r = consumed.then(|| q.try_copy(s, first.observed, &mut out).unwrap());
            // The exact native producer returns an error on publish failure and
            // then asks History to discard the ticket. Pause it between those
            // two operations, as a capture callback can run in that interval.
            let held = q.slot.lock().unwrap();
            let next = window(base, FRAME as u64, Duration::from_millis(20));
            assert!(!q.publish_clocked(old, next, &[-0.25; PLAYED_WINDOW]));
            drop(held);
            out.fill(f32::NAN);
            if let Some(receipt) = r {
                assert!(!q.receipt_current(s, receipt.sequence),
                    "consumed old reference remained authoritative after failed new publish");
            } else {
                assert!(q.try_copy(s, next.observed, &mut out).is_none(),
                    "old unread buffer escaped before History cleanup");
            }
            assert!(out.iter().all(|v| v.is_nan()));
            assert!(q.begin_at(base).is_none());
            // Delayed old cleanup cannot erase the already armed first fresh
            // receipt, even when the same output/scope is reused.
            assert!(q.arm_scope(s));
            let fresh = q.begin_at(at(base, Duration::from_millis(40))).unwrap();
            assert!(!old.same_scope(fresh));
            let w = window(base, 2 * FRAME as u64, Duration::from_millis(40));
            let pcm = [0.125; PLAYED_WINDOW];
            assert!(q.publish_clocked(fresh, w, &pcm));
            q.discard_ticket(old);
            assert!(!q.publish_clocked(old, next, &[-0.25; PLAYED_WINDOW]));
            assert!(q.try_copy(s, w.observed, &mut out).is_some());
            assert_eq!(out, pcm);
        }
    }

    #[test]
    fn w53_m52h_consecutive_partial_rate_and_counter_cuts_reject_old_playback_and_recover() {
        let q = PresentedQueue::new();
        let base = PcmTime::now();
        let s = scope(14);
        assert!(q.attach_once());
        let mut last = None;
        let mut prior = None;
        let mut out = [f32::NAN; PLAYED_WINDOW];
        for i in 0..4u64 {
            assert!(q.arm_scope(s));
            let offset = Duration::from_millis(i * 100);
            let t = q.begin_at(at(base, offset)).unwrap();
            let start = (i + 1) * (4 * FRAME as u64);
            let w = window(base, start, offset);
            let level = (i as f32 + 1.0) / 8.0;
            let pcm = [level; PLAYED_WINDOW];
            assert!(q.publish_clocked(t, w, &pcm));
            if let Some((old_t, old_w)) = prior {
                q.discard_ticket(old_t);
                assert!(!q.publish_clocked(old_t, old_w, &[0.75; PLAYED_WINDOW]));
            }
            // Earlier capture misses but must leave the first complete
            // coherent window available to the correctly timed capture.
            out.fill(f32::NAN);
            assert!(q.try_copy(s, at(w.started, Duration::from_millis(1)), &mut out).is_none());
            assert!(out.iter().all(|v| v.is_nan()));
            let r = q.try_copy(s, w.observed, &mut out).unwrap();
            assert_eq!(out, pcm);
            if let Some(previous) = last {
                assert_eq!(r.sequence, previous + 2);
            }
            last = Some(r.sequence);
            let mut broken = window(base, start + FRAME as u64, offset + Duration::from_millis(20));
            match i {
                0 => { // Truncated period, exact 1ms rejection boundary.
                    broken.ended = at(broken.started, WINDOW_LENGTH - Duration::from_millis(1));
                    broken.observed = at(broken.ended, Duration::from_millis(1));
                }
                1 => { // Wrong sample-time conversion following a graph-rate change.
                    broken.ended = at(broken.started, Duration::from_nanos(PLAYED_WINDOW as u64*1_000_000_000/44_100));
                    broken.observed = at(broken.ended, Duration::from_millis(1));
                }
                2 => { // PCM sample counter discontinuity.
                    broken.first_sample += 1;
                }
                _ => { // A coherent-looking new block still has a timestamp gap.
                    broken = window(base, start + FRAME as u64, offset + Duration::from_millis(24));
                }
            }
            assert!(!q.publish_clocked(t, broken, &[-level; PLAYED_WINDOW]));
            assert!(!q.receipt_current(s, r.sequence));
            assert!(q.begin_at(base).is_none());
            out.fill(f32::NAN);
            assert!(q.try_copy(s, broken.observed, &mut out).is_none());
            assert!(out.iter().all(|v| v.is_nan()));
            prior = Some((t, broken));
        }
    }

    #[test]
    fn w53_m57f_repeated_frontier_does_not_refresh_time_and_wrap_requires_rearm() {
        let q = PresentedQueue::new();
        let base = PcmTime::now();
        let s = scope(14);
        assert!(q.attach_once() && q.arm_scope(s));
        let old = q.begin_at(base).unwrap();
        let last = u64::MAX - PLAYED_WINDOW as u64;
        let first = window(base, last - FRAME as u64, Duration::ZERO);
        let pcm = [0.25; PLAYED_WINDOW];
        assert!(q.publish_clocked(old, first, &pcm));

        // A fresher poll at the same played frontier is not new evidence.
        // Neither the original buffer nor its presentation time may change.
        for i in 1..=4 {
            let stalled = window(base, first.first_sample, Duration::from_millis(i));
            assert!(!q.publish_clocked(old, stalled, &[-0.5; PLAYED_WINDOW]));
        }
        let mut out = [f32::NAN; PLAYED_WINDOW];
        let capture = at(first.ended, Duration::from_millis(6));
        let r = q.try_copy(s, capture, &mut out).unwrap();
        assert_eq!(r.window_ended.monotonic, first.ended.monotonic);
        assert_eq!(r.window_ended.wall, first.ended.wall);
        assert_eq!(out, pcm);
        assert!(q.try_copy(s, capture, &mut out).is_none());

        let final_window = window(base, last, Duration::from_millis(20));
        assert!(q.publish_clocked(old, final_window, &pcm));
        let final_receipt = q.try_copy(s, final_window.observed, &mut out).unwrap();
        assert_eq!(final_receipt.sequence, r.sequence + 1);
        assert!(q.receipt_current(s, final_receipt.sequence));

        // This stride is the first whose exclusive end cannot be represented.
        // The old receipt loses authority before any low wrapped index arrives.
        let overflow = window(base, last + FRAME as u64, Duration::from_millis(40));
        assert!(!q.publish_clocked(old, overflow, &pcm));
        assert!(!q.receipt_current(s, final_receipt.sequence));
        assert!(q.begin_at(base).is_none());
        let wrapped = window(base, FRAME as u64, Duration::from_millis(60));
        assert!(!q.publish_clocked(old, wrapped, &pcm));
        assert!(q.try_copy(s, wrapped.observed, &mut out).is_none());

        assert!(q.arm_scope(s));
        let fresh = q.begin_at(wrapped.started).unwrap();
        let clean = [0.0; PLAYED_WINDOW];
        assert!(q.publish_clocked(fresh, wrapped, &clean));
        q.discard_ticket(old);
        let new = q.try_copy(s, wrapped.observed, &mut out).unwrap();
        assert_eq!(new.sequence, final_receipt.sequence + 2);
        assert_eq!(out, clean);
        assert!(q.try_copy(s, wrapped.observed, &mut out).is_none());
    }

    #[test]
    fn w53_m57f_mapped_capture_deadlines_are_strict_on_both_clocks() {
        let base = PcmTime::now();
        let s = scope(14);
        let pcm = [0.5; PLAYED_WINDOW];
        let tick = Duration::from_nanos(1);
        for bad in ["observed_age", "stride_time", "capture_skew"] {
            let q = PresentedQueue::new();
            assert!(q.attach_once() && q.arm_scope(s));
            let ticket = q.begin_at(base).unwrap();
            let mut first = window(base, 0, Duration::ZERO);
            first.observed = at(first.ended, MAX_RECEIPT_AGE - tick);
            assert!(q.publish_clocked(ticket, first, &pcm));
            let mut out = [f32::NAN; PLAYED_WINDOW];
            let mut capture = at(first.ended, MAX_CAPTURE_AGE - tick);
            capture.wall -= CLOCK_SKEW - tick;
            let r = q.try_copy(s, capture, &mut out).unwrap();
            assert_eq!(out, pcm);
            assert!(q.receipt_current(s, r.sequence));

            let mut next = window(base, FRAME as u64, Duration::from_millis(20));
            match bad {
                "observed_age" => {
                    next.observed = at(next.ended, MAX_RECEIPT_AGE);
                    assert!(!q.publish_clocked(ticket, next, &pcm));
                    assert!(!q.receipt_current(s, r.sequence));
                }
                "stride_time" => {
                    next = window(base, FRAME as u64, Duration::from_millis(22));
                    assert!(!q.publish_clocked(ticket, next, &pcm));
                    assert!(!q.receipt_current(s, r.sequence));
                }
                _ => {
                    assert!(q.publish_clocked(ticket, next, &pcm));
                    let mut skewed = next.observed;
                    skewed.wall += CLOCK_SKEW;
                    out.fill(f32::NAN);
                    assert!(q.try_copy(s, skewed, &mut out).is_none());
                    assert!(q.try_copy(s, next.observed, &mut out).is_none());
                    assert!(out.iter().all(|v| v.is_nan()));
                }
            }
        }
    }
}
