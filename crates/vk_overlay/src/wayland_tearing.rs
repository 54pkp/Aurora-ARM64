//! Passive Wayland WSI evidence, not a tear-control object or a scanout receipt.
//! The implicit layer borrows application surfaces. It must never create a
//! tearing-control object on them, change their present modes, or turn this
//! observation into a successful setter. Ticket/scope authorization stays at ingress.
use crate::frame_pacing::{ACTIVE_WINDOW, ClockSample};
use crate::vk_abi::{
    VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_FIFO_RELAXED_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR,
    VK_PRESENT_MODE_MAILBOX_KHR,
};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{LazyLock, Mutex};
#[cfg(test)]
use std::time::Duration;

const MAX_RETIRED_CHAINS: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativeMode {
    Immediate,
    Mailbox,
    Fifo,
    FifoRelaxed,
}

impl NativeMode {
    fn decode(raw: i32) -> Option<Self> {
        match raw {
            VK_PRESENT_MODE_IMMEDIATE_KHR => Some(Self::Immediate),
            VK_PRESENT_MODE_MAILBOX_KHR => Some(Self::Mailbox),
            VK_PRESENT_MODE_FIFO_KHR => Some(Self::Fifo),
            VK_PRESENT_MODE_FIFO_RELAXED_KHR => Some(Self::FifoRelaxed),
            _ => None,
        }
    }
}

// The basic (no create/present pNext) path has an immutable creation mode.
// An unexamined extension on a present may change the mode for later frames;
// never resume guessing even if the next present omits that extension.
pub(super) struct FixedMode(AtomicI32);

impl FixedMode {
    pub(super) fn new(raw: i32, known_plain_wayland: bool) -> Self {
        Self(AtomicI32::new(if known_plain_wayland { raw } else { -1 }))
    }

    pub(super) fn note_extended_present(&self) {
        self.0.store(-1, Ordering::Release);
    }

    pub(super) fn get(&self) -> Option<NativeMode> {
        NativeMode::decode(self.0.load(Ordering::Acquire))
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(crate) struct NativeModeWitness {
    pub(crate) local: u64,
    pub(crate) chain: u64,
    pub(crate) submit_sequence: u64,
    pub(crate) mode: NativeMode,
}

#[derive(Clone, Copy)]
pub(super) struct Source {
    pub(super) local: u64,
    pub(super) chain: u64,
    pub(super) device: usize,
    pub(super) instance: usize,
    pub(super) mode: NativeMode,
}

#[derive(Default)]
struct Tracker {
    last_sequence: u64,
    active: Vec<(u64, Option<Source>)>,
    candidate: Option<(u64, Source, ClockSample)>,
    last: Option<(NativeModeWitness, Source, ClockSample)>,
    clock: Option<ClockSample>,
    retired_chains: HashSet<u64>,
    retired_order: VecDeque<u64>,
    min_connection: u64,
}

impl Tracker {
    fn record_retired_chain(&mut self, chain: u64) {
        if chain == 0 || !self.retired_chains.insert(chain) {
            return;
        }
        self.retired_order.push_back(chain);
        if self.retired_order.len() > MAX_RETIRED_CHAINS
            && let Some(evicted) = self.retired_order.pop_front()
        {
            self.retired_chains.remove(&evicted);
        }
    }

    fn is_retired_chain(&self, chain: u64) -> bool {
        chain != 0 && self.retired_chains.contains(&chain)
    }

    fn observe_clock(&mut self, at: ClockSample) {
        // A read can occur between submit and completion while no last
        // witness exists. Its actual observed discontinuity must still
        // retire the in-flight candidate, even if both endpoint clocks
        // later look close after a wall correction.
        if self.clock.replace(at).is_some_and(|prior| at.continuous_age(prior).is_none()) {
            self.candidate = None;
            self.last = None;
        }
        if self.candidate.is_some_and(|(_, _, began)|
            !at.continuous_age(began).is_some_and(|age| age < ACTIVE_WINDOW))
        {
            self.candidate = None;
        }
    }

    fn cancel_matching(&mut self, matches: impl Fn(&Source) -> bool) {
        if self.candidate.is_some_and(|(_, s, _)| matches(&s)) {
            self.candidate = None;
        }
        if self.last.is_some_and(|(_, s, _)| matches(&s)) {
            self.last = None;
        }
        self.active.retain(|&(_, src)| !src.is_some_and(|s| matches(&s)));
    }

    fn cancel_all(&mut self) {
        self.candidate = None;
        self.last = None;
        self.active.clear();
    }

    fn start(&mut self, source: Option<Source>, at: ClockSample) -> Option<u64> {
        if let Some(s) = source {
            // A delayed callback for an already-retired swapchain or an older
            // connection must never resurrect stale mode proof or disturb a live chain.
            // A disconnected (0) sample may have been captured before
            // the queue/driver call while another queue already presented
            // under a new connection. It is not a competing current submit:
            // reject it before clearing the current candidate or witness.
            // Authoritative disconnect reads still cancel all evidence.
            if self.is_retired_chain(s.chain)
                || s.local == 0 || s.local < self.min_connection
            {
                return None;
            }
            if s.local > self.min_connection {
                self.min_connection = s.local;
                self.cancel_matching(|other| other.local != s.local);
            }
        }
        self.observe_clock(at);
        self.last = None;
        self.candidate = None;
        // Saturation is terminal: never recycle a sequence even at wraparound.
        let seq = self.last_sequence.checked_add(1)?;
        self.last_sequence = seq;
        if self.active.is_empty() {
            self.candidate = source
                .filter(|s| s.local != 0 && s.chain != 0)
                .map(|s| (seq, s, at));
        }
        self.active.push((seq, source));
        Some(seq)
    }

    fn finish(&mut self, sequence: u64, accepted: bool, current_local: u64, at: ClockSample) {
        let Some(pos) = self.active.iter().position(|&(seq, _)| seq == sequence) else {
            // Late or duplicate finish for an already-retired/cancelled submit:
            // never rewind the clock, underflow active, or disturb a successor chain.
            return;
        };
        let (_, src) = self.active.swap_remove(pos);
        if current_local != 0 && current_local > self.min_connection {
            self.min_connection = current_local;
            self.cancel_matching(|other| other.local != current_local);
        }
        self.observe_clock(at);
        if !self.active.is_empty() {
            return;
        }
        let Some((seq, source, began)) = self.candidate.take() else { return };
        if seq != sequence
            || !accepted
            || current_local == 0
            || current_local != source.local
            || current_local < self.min_connection
            || self.is_retired_chain(source.chain)
            || src.is_none_or(|s| s.chain != source.chain || s.local != source.local)
            || !at.continuous_age(began).is_some_and(|age| age < ACTIVE_WINDOW)
        {
            return;
        }
        self.last = Some((NativeModeWitness {
            local: source.local,
            chain: source.chain,
            submit_sequence: seq,
            mode: source.mode,
        }, source, at));
    }

    fn invalidate(&mut self, matches: impl Fn(&Source) -> bool) {
        let mut retired = Vec::new();
        if let Some((_, s, _)) = self.candidate.filter(|(_, s, _)| matches(s)) {
            retired.push(s.chain);
            self.candidate = None;
        }
        if let Some((_, s, _)) = self.last.filter(|(_, s, _)| matches(s)) {
            retired.push(s.chain);
            self.last = None;
        }
        self.active.retain(|&(_, src)| {
            if let Some(s) = src && matches(&s) {
                retired.push(s.chain);
                false
            } else {
                true
            }
        });
        for chain in retired {
            self.record_retired_chain(chain);
        }
    }

    fn retire_chain(&mut self, chain: u64) {
        self.record_retired_chain(chain);
        self.cancel_matching(|s| s.chain == chain);
    }

    fn read(&mut self, local: u64, chain: u64, at: ClockSample) -> Option<NativeModeWitness> {
        self.observe_clock(at);
        let (witness, _, accepted_at) = self.last?;
        if !at.continuous_age(accepted_at).is_some_and(|age| age < ACTIVE_WINDOW)
            || self.is_retired_chain(witness.chain)
        {
            self.last = None;
            return None;
        }
        (local == witness.local && chain == witness.chain).then_some(witness)
    }

    fn read_for_connection(&mut self, current: u64, requested: u64, chain: u64,
        at: ClockSample) -> Option<NativeModeWitness> {
        // The authoritative current connection, never the caller's requested
        // stale ID, retires unaccepted and last observations. A stale reader
        // cannot cancel a valid successor witness or rebind the old mode.
        if current == 0 {
            self.cancel_all();
            self.observe_clock(at);
            return None;
        }
        if current < self.min_connection {
            return None;
        }
        if current > self.min_connection {
            self.min_connection = current;
        }
        self.cancel_matching(|source| source.local != current);
        if requested != current {
            self.observe_clock(at);
            return None;
        }
        self.read(requested, chain, at)
    }
}

static TRACKER: LazyLock<Mutex<Tracker>> = LazyLock::new(|| Mutex::new(Tracker::default()));

pub(super) struct Submit(Option<u64>);

pub(super) fn begin(source: Option<Source>) -> Submit {
    Submit(TRACKER.lock().ok().and_then(|mut s| s.start(source, ClockSample::now())))
}

impl Submit {
    pub(super) fn finish(mut self, accepted: bool, current_local: u64) -> Option<NativeModeWitness> {
        let seq = self.0.take()?;
        let mut s = TRACKER.lock().ok()?;
        s.finish(seq, accepted, current_local, ClockSample::now());
        s.last.map(|(w, _, _)| w).filter(|w| w.submit_sequence == seq)
    }
}

impl Drop for Submit {
    fn drop(&mut self) {
        if let Some(seq) = self.0.take() && let Ok(mut s) = TRACKER.lock() {
            s.finish(seq, false, 0, ClockSample::now());
        }
    }
}

pub(super) fn retire_chain(chain: u64) {
    if let Ok(mut s) = TRACKER.lock() { s.retire_chain(chain); }
}

pub(super) fn retire_device(device: usize) {
    if let Ok(mut s) = TRACKER.lock() { s.invalidate(|v| v.device == device); }
}

pub(super) fn retire_instance(instance: usize) {
    if let Ok(mut s) = TRACKER.lock() { s.invalidate(|v| v.instance == instance); }
}

/// Only the current connection and the requested live chain may read. A caller
/// must independently establish its managed scope and bind its own ticket. This
/// record says nothing about who requested the mode, VBlank, or physical scanout.
pub(crate) fn native_mode_readback(local: u64, chain: u64) -> Option<NativeModeWitness> {
    if local == 0 || chain == 0 || !crate::net::is_enabled() { return None; }
    let mut s = TRACKER.lock().ok()?;
    s.read_for_connection(crate::net::shared().connection_generation(), local, chain, ClockSample::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(chain: u64) -> Source {
        Source { local: 5, chain, device: 7, instance: 9, mode: NativeMode::Immediate }
    }

    #[test]
    fn only_plain_known_modes_and_no_extension_reversion() {
        for (raw, expected) in [(0, NativeMode::Immediate), (1, NativeMode::Mailbox),
                                (2, NativeMode::Fifo), (3, NativeMode::FifoRelaxed)] {
            let mode = FixedMode::new(raw, true);
            assert_eq!(mode.get(), Some(expected));
            mode.note_extended_present();
            assert_eq!(mode.get(), None);
        }
        assert_eq!(FixedMode::new(0, false).get(), None);
        assert_eq!(FixedMode::new(99, true).get(), None);
    }

    #[test]
    fn driver_accepted_and_same_connection_chain_and_fresh_only() {
        let now = ClockSample::now();
        let mut t = Tracker::default();
        let a = t.start(Some(source(10)), now).unwrap();
        assert_eq!(t.read(5, 10, now), None);
        t.finish(a, true, 5, now);
        assert_eq!(t.read(5, 10, now).unwrap().submit_sequence, a);
        assert_eq!(t.read(6, 10, now), None);
        assert_eq!(t.read(5, 11, now), None);
        assert_eq!(t.read(5, 10, now.advanced(ACTIVE_WINDOW, ACTIVE_WINDOW)), None);
        for (target, accepted, generation) in [(Some(source(10)), false, 5),
                                               (Some(source(10)), true, 6), (None, true, 5)] {
            let b = t.start(target, now).unwrap();
            assert!(b > a);
            t.finish(b, accepted, generation, now);
            assert!(t.read(5, 10, now).is_none());
        }
    }

    #[test]
    fn overlapping_retired_and_replaced_submits_do_not_republish() {
        let now = ClockSample::now();
        let mut t = Tracker::default();
        let a = t.start(Some(source(10)), now).unwrap();
        let b = t.start(Some(source(11)), now).unwrap();
        t.finish(b, true, 5, now);
        t.finish(a, true, 5, now);
        assert!(t.read(5, 10, now).is_none() && t.read(5, 11, now).is_none());
        let a = t.start(Some(source(10)), now).unwrap();
        t.invalidate(|s| s.chain == 10);
        t.finish(a, true, 5, now);
        assert!(t.read(5, 10, now).is_none());
        let b = t.start(Some(source(11)), now).unwrap();
        t.finish(b, true, 5, now);
        t.invalidate(|s| s.device == 7);
        assert!(t.read(5, 11, now).is_none());
    }

    #[test]
    fn w52_inflight_read_observes_clock_aba_and_retired_connection() {
        let start = ClockSample::now();
        let mut tracker = Tracker::default();
        let a = tracker.start(Some(source(10)), start).unwrap();
        let discontinuity = start.advanced(Duration::from_millis(1), Duration::from_secs(4));
        assert!(tracker.read_for_connection(5, 5, 10, discontinuity).is_none());
        // Endpoints now resemble a continuous short call again, but the
        // observed in-flight discontinuity permanently retired this submit.
        let recovered = start.advanced(Duration::from_millis(2), Duration::from_millis(2));
        tracker.finish(a, true, 5, recovered);
        assert!(tracker.read_for_connection(5, 5, 10, recovered).is_none());

        let b = tracker.start(Some(source(10)), recovered).unwrap();
        assert!(tracker.read_for_connection(6, 5, 10, recovered).is_none());
        // Even an old callback carrying its earlier local value cannot
        // resurrect an observation already fenced by a new connection.
        tracker.finish(b, true, 5, recovered);
        assert!(tracker.read_for_connection(5, 5, 10, recovered).is_none());
        let next = Source { local: 6, chain: 11, ..source(10) };
        let c = tracker.start(Some(next), recovered).unwrap();
        tracker.finish(c, true, 6, recovered);
        assert!(tracker.read_for_connection(6, 5, 10, recovered).is_none());
        assert_eq!(tracker.read_for_connection(6, 6, 11, recovered).unwrap().submit_sequence, c);
        assert!(tracker.read_for_connection(0, 6, 11, recovered).is_none());
        assert!(tracker.read_for_connection(6, 6, 11, recovered).is_none());
    }

    #[test]
    fn w52_timed_out_or_suspended_present_never_republishes_borrowed_mode() {
        let now = ClockSample::now();
        let resumed = now.advanced(Duration::from_millis(1), Duration::from_secs(4));
        let mut tracker = Tracker::default();
        let a = tracker.start(Some(source(10)), now).unwrap();
        tracker.finish(a, true, 5, now);
        assert!(tracker.read(5, 10, resumed).is_none());
        assert!(tracker.read(5, 10, now).is_none()); // Never resurrect that witness.

        let a = tracker.start(Some(source(10)), now).unwrap();
        tracker.finish(a, true, 5, resumed);
        assert!(tracker.read(5, 10, resumed).is_none());

        let fresh = Source { device: 8, instance: 11, ..source(20) };
        let b = tracker.start(Some(fresh), resumed).unwrap();
        tracker.invalidate(|s| s.device == 7);
        tracker.finish(b, true, 5, resumed);
        assert_eq!(tracker.read(5, 20, resumed).unwrap().submit_sequence, b);
        let expired = resumed.advanced(ACTIVE_WINDOW, ACTIVE_WINDOW);
        assert!(tracker.read(5, 20, expired).is_none());
        let c = tracker.start(Some(fresh), resumed).unwrap();
        tracker.finish(c, true, 5, expired);
        assert!(tracker.read(5, 20, expired).is_none());
    }

    #[test]
    fn w52_m28c_recreated_chain_recovers_despite_inflight_retired_callback() {
        let t0 = ClockSample::now();
        let t1 = t0.advanced(Duration::from_millis(5), Duration::from_millis(5));
        let t2 = t0.advanced(Duration::from_millis(10), Duration::from_millis(10));
        let mut tracker = Tracker::default();

        // Old swapchain enters present, then swapchain recreation retires it before completion.
        let old_seq = tracker.start(Some(source(10)), t0).unwrap();
        tracker.retire_chain(10);

        // Recreated swapchain 11 recovers immediately even while old callback is still in flight.
        let new_seq = tracker.start(Some(source(11)), t1).unwrap();
        tracker.finish(new_seq, true, 5, t1);
        assert_eq!(
            tracker.read_for_connection(5, 5, 11, t1).unwrap(),
            NativeModeWitness {
                local: 5,
                chain: 11,
                submit_sequence: new_seq,
                mode: NativeMode::Immediate,
            }
        );

        // Late finish (even with an earlier timestamp or duplicate finish) and late start
        // for retired chain 10 must never resurrect 10, underflow active, or disturb 11.
        tracker.finish(old_seq, true, 5, t0);
        tracker.finish(old_seq, false, 0, t2);
        assert!(tracker.start(Some(source(10)), t2).is_none());
        assert!(tracker.read_for_connection(5, 5, 10, t2).is_none());
        assert_eq!(
            tracker.read_for_connection(5, 5, 11, t2).unwrap().submit_sequence,
            new_seq
        );
    }

    #[test]
    fn w52_m28c_foreground_background_switch_revokes_and_recovers_same_or_reconnected_chain() {
        let t0 = ClockSample::now();
        let mut tracker = Tracker::default();

        // Foreground frame proves tearing mode on chain 10.
        let f1 = tracker.start(Some(source(10)), t0).unwrap();
        tracker.finish(f1, true, 5, t0);
        assert_eq!(tracker.read_for_connection(5, 5, 10, t0).unwrap().submit_sequence, f1);

        // Background switch: connection drops (0) while an in-flight present is pending.
        let stale_inflight = tracker.start(Some(source(10)), t0).unwrap();
        assert!(tracker.read_for_connection(0, 5, 10, t0).is_none());

        // Foreground returns on the SAME surviving swapchain 10 under new connection 6.
        let t_fg = t0.advanced(Duration::from_millis(20), Duration::from_millis(20));
        let reconnected = Source { local: 6, ..source(10) };
        let f2 = tracker.start(Some(reconnected), t_fg).unwrap();
        tracker.finish(f2, true, 6, t_fg);
        assert_eq!(tracker.read_for_connection(6, 6, 10, t_fg).unwrap().submit_sequence, f2);

        // Late callbacks and stale readers from connection 5 cannot clobber connection 6.
        tracker.finish(stale_inflight, true, 5, t0);
        assert!(tracker.start(Some(source(10)), t_fg).is_none());
        assert!(tracker.read_for_connection(5, 5, 10, t_fg).is_none());
        assert_eq!(tracker.read_for_connection(6, 6, 10, t_fg).unwrap().submit_sequence, f2);
    }

    #[test]
    fn w52_m28c_partial_present_failure_and_independent_output_isolation() {
        let t0 = ClockSample::now();
        let t1 = t0.advanced(Duration::from_millis(4), Duration::from_millis(4));
        let t2 = t0.advanced(Duration::from_millis(8), Duration::from_millis(8));
        let mut tracker = Tracker::default();

        let out_a = source(10);
        let out_b = Source { device: 8, instance: 11, mode: NativeMode::Fifo, ..source(20) };

        // Output A proves a frame, then a multi-chain present fails partially on A while B is healthy.
        let s1 = tracker.start(Some(out_a), t0).unwrap();
        tracker.finish(s1, true, 5, t0);
        assert!(tracker.read_for_connection(5, 5, 10, t0).is_some());

        let multi = tracker.start(None, t1).unwrap();
        tracker.finish(multi, false, 0, t1);
        tracker.retire_chain(10); // Partial failure retires only A, preserving healthy sibling B.
        assert!(tracker.read_for_connection(5, 5, 10, t1).is_none());

        // Healthy independent output B recovers cleanly on its next single-chain present.
        let sb = tracker.start(Some(out_b), t2).unwrap();
        tracker.invalidate(|s| s.device == 7); // Unrelated output A device loss.
        tracker.invalidate(|s| s.instance == 9); // Unrelated output A instance teardown.
        tracker.finish(sb, true, 5, t2);
        assert_eq!(
            tracker.read_for_connection(5, 5, 20, t2).unwrap(),
            NativeModeWitness {
                local: 5,
                chain: 20,
                submit_sequence: sb,
                mode: NativeMode::Fifo,
            }
        );

        // Late callback from failed output A cannot affect output B.
        assert!(tracker.start(Some(out_a), t2).is_none());
        assert_eq!(tracker.read_for_connection(5, 5, 20, t2).unwrap().submit_sequence, sb);
    }


    #[test]
    fn w53_m47p_recreated_chain_requires_fresh_mode_evidence_after_loss() {
        let mut tracker = Tracker::default();
        let now = ClockSample::now();
        let original_fifo = FixedMode::new(VK_PRESENT_MODE_FIFO_KHR, true);
        let immediate = FixedMode::new(VK_PRESENT_MODE_IMMEDIATE_KHR, true);
        // Same device, instance and connection throughout. Only the native
        // source generation and newly accepted presents qualify each witness.
        let source_for = |chain, mode: &FixedMode| {
            mode.get().map(|mode| Source { mode, ..source(chain) })
        };
        let read = |tracker: &mut Tracker, chain| tracker.read_for_connection(5, 5, chain, now);

        let fifo = tracker.start(source_for(10, &original_fifo), now).unwrap();
        tracker.finish(fifo, true, 5, now);
        assert_eq!(read(&mut tracker, 10).unwrap().mode, NativeMode::Fifo);

        tracker.retire_chain(10);
        assert_eq!(read(&mut tracker, 10), None);
        let on = tracker.start(source_for(11, &immediate), now).unwrap();
        assert_eq!(read(&mut tracker, 11), None);
        tracker.finish(on, true, 5, now);
        assert_eq!(read(&mut tracker, 11).unwrap().mode, NativeMode::Immediate);
        assert_eq!(read(&mut tracker, 10), None);

        // The application used an unexamined present extension. Match the
        // hook's ordering: forget the fixed mode and retire its old source
        // before submitting unproven evidence. The earlier callback cannot
        // complete into that old mode or prove anything for its successor.
        let queued = tracker.start(source_for(11, &immediate), now).unwrap();
        immediate.note_extended_present();
        tracker.retire_chain(11);
        assert!(source_for(11, &immediate).is_none());
        assert_eq!(read(&mut tracker, 11), None);
        let unproven = FixedMode::new(VK_PRESENT_MODE_IMMEDIATE_KHR, false);
        let unknown = tracker.start(source_for(12, &unproven), now).unwrap();
        tracker.finish(unknown, true, 5, now);
        assert_eq!(read(&mut tracker, 12), None);

        // After the off/recreate path only a fresh accepted FIFO frame proves
        // the original mode. The earlier Immediate proof is not a restore ACK.
        tracker.retire_chain(12);
        let restored = FixedMode::new(VK_PRESENT_MODE_FIFO_KHR, true);
        let rejected = tracker.start(source_for(13, &restored), now).unwrap();
        tracker.finish(rejected, false, 0, now);
        assert_eq!(read(&mut tracker, 13), None);
        let off = tracker.start(source_for(13, &restored), now).unwrap();
        tracker.finish(off, true, 5, now);
        tracker.finish(queued, true, 5, now);
        assert!(tracker.start(Some(source(11)), now).is_none());
        assert_eq!(read(&mut tracker, 11), None);
        assert_eq!(read(&mut tracker, 12), None);
        assert_eq!(
            read(&mut tracker, 13),
            Some(NativeModeWitness {
                local: 5,
                chain: 13,
                submit_sequence: off,
                mode: NativeMode::Fifo,
            })
        );
    }

    #[test]
    fn m51w_disconnected_snapshot_cannot_retire_reconnected_fifo_mode() {
        let t0 = ClockSample::now();
        let tick = |ms| t0.advanced(Duration::from_millis(ms), Duration::from_millis(ms));
        let mut tracker = Tracker::default();
        let immediate = FixedMode::new(VK_PRESENT_MODE_IMMEDIATE_KHR, true);
        let fifo = FixedMode::new(VK_PRESENT_MODE_FIFO_KHR, true);
        // Same physical surface/device and instance, newly created chain
        // for the user's restore-VSync request. No setter or compositor.
        let first = Source { mode: immediate.get().unwrap(), ..source(10) };
        let begin = tracker.start(Some(first), tick(0)).unwrap();
        tracker.finish(begin, true, 5, tick(1));
        assert_eq!(tracker.read_for_connection(5, 5, 10, tick(1)).unwrap().mode, NativeMode::Immediate);
        let old_callback = tracker.start(Some(first), tick(2)).unwrap();
        tracker.retire_chain(10);
        let restored = Source { chain: 11, mode: fifo.get().unwrap(), ..first };
        let lost_callback = tracker.start(Some(restored), tick(3)).unwrap();
        assert!(tracker.read_for_connection(0, 5, 11, tick(4)).is_none());

        // The actual hook captures local=0 before taking the queue and later
        // constructing Source in forward(). This captured sample can enter
        // much later, when the same surviving FIFO chain is reconnected.
        let disconnected = Source { local: 0, ..restored };
        let current = Source { local: 6, ..restored };
        let rejected = tracker.start(Some(current), tick(5)).unwrap();
        tracker.finish(rejected, false, 0, tick(6));
        assert!(tracker.read_for_connection(6, 6, 11, tick(6)).is_none());
        let good = tracker.start(Some(current), tick(7)).unwrap();
        tracker.finish(good, true, 6, tick(8));
        let proof = NativeModeWitness { local: 6, chain: 11, submit_sequence: good, mode: NativeMode::Fifo };
        assert_eq!(tracker.read_for_connection(6, 6, 11, tick(8)), Some(proof));
        tracker.finish(old_callback, true, 5, tick(2));
        tracker.finish(lost_callback, true, 5, tick(3));
        let late = tracker.start(Some(disconnected), tick(9));
        // Demonstrate the exact loss, not only the admission return code.
        // If admitted by old code, late "success" for 6 cannot prove its
        // local=0 sample and destroys the previous valid FIFO witness.
        if let Some(late) = late {
            tracker.finish(late, true, 6, tick(10));
        }
        assert_eq!(tracker.read_for_connection(6, 6, 11, tick(10)), Some(proof));
        assert!(late.is_none());
        assert!(tracker.read_for_connection(6, 5, 10, tick(10)).is_none());

        // A real later failed present must revoke that witness. Only a new
        // accepted same-chain FIFO call can recover; no false success.
        let fail = tracker.start(Some(current), tick(11)).unwrap();
        tracker.finish(fail, false, 0, tick(12));
        assert!(tracker.read_for_connection(6, 6, 11, tick(12)).is_none());
        let next = tracker.start(Some(current), tick(13)).unwrap();
        tracker.finish(next, true, 6, tick(14));
        assert_eq!(tracker.read_for_connection(6, 6, 11, tick(14)).unwrap().submit_sequence, next);
    }

    #[test]
    fn m51w_unbound_capture_cannot_poison_current_inflight_but_real_ambiguity_still_can() {
        let t0 = ClockSample::now();
        let tick = |ms| t0.advanced(Duration::from_millis(ms), Duration::from_millis(ms));
        let mut tracker = Tracker::default();
        let old = Source { local: 0, mode: NativeMode::Immediate, ..source(10) };
        let current = Source { local: 6, mode: NativeMode::Fifo, ..source(11) };
        let fresh = tracker.start(Some(current), tick(1)).unwrap();
        let delayed = tracker.start(Some(old), tick(2));
        tracker.finish(fresh, true, 6, tick(3));
        if let Some(seq) = delayed {
            tracker.finish(seq, true, 6, tick(4));
        }
        assert_eq!(tracker.read_for_connection(6, 6, 11, tick(4)).map(|w| (w.mode, w.submit_sequence)), Some((NativeMode::Fifo, fresh)));
        assert!(delayed.is_none());
        // Nonzero stale source and zero source both leave a valid current
        // observation alone, whereas a real unattributed present is ambiguous.
        assert!(tracker.start(Some(Source { local: 5, ..old }), tick(5)).is_none());
        assert!(tracker.start(Some(old), tick(5)).is_none());
        assert_eq!(tracker.read_for_connection(6, 6, 11, tick(5)).unwrap().submit_sequence, fresh);
        let next = tracker.start(Some(current), tick(6)).unwrap();
        let unknown = tracker.start(None, tick(7)).unwrap();
        tracker.finish(unknown, false, 0, tick(8));
        tracker.finish(next, true, 6, tick(9));
        assert!(tracker.read_for_connection(6, 6, 11, tick(9)).is_none());
        let recovered = tracker.start(Some(current), tick(10)).unwrap();
        tracker.finish(recovered, true, 6, tick(11));
        assert_eq!(tracker.read_for_connection(6, 6, 11, tick(11)).unwrap().submit_sequence, recovered);
        // An authoritative disconnect (not a previously captured value)
        // still immediately cancels and prevents both old and late proof.
        assert!(tracker.read_for_connection(0, 6, 11, tick(12)).is_none());
        assert!(tracker.read_for_connection(6, 6, 11, tick(12)).is_none());
    }

    #[test]
    fn w52_m28c_same_frame_half_rate_and_tearing_revocation_and_recovery() {
        // Coordinated synthetic dispatch covering half_rate + wayland_tearing on the
        // same frame boundaries (recreate, partial failure, late callback), while
        // preserving real half_rate capability reporting.
        let t0 = ClockSample::now();
        let t1 = t0.advanced(Duration::from_millis(5), Duration::from_millis(5));
        let mut tearing = Tracker::default();

        let dev = 28_009usize;
        let sw_old = 9001u64;
        let sw_sibling = 9002u64;
        let old_src = Source { local: 5, chain: 28_100, device: dev, instance: 28_010, mode: NativeMode::Immediate };
        let sibling_src = Source { local: 5, chain: 28_101, device: dev, instance: 28_010, mode: NativeMode::Mailbox };
        let new_src = Source { local: 5, chain: 28_102, device: dev, instance: 28_010, mode: NativeMode::Immediate };

        // Same-frame present enters both modules; then partial failure retires sw_old only.
        let tear_old = tearing.start(Some(old_src), t0).unwrap();
        let multi = tearing.start(None, t0).unwrap();
        tearing.finish(multi, false, 0, t0);
        tearing.retire_chain(old_src.chain);
        crate::half_rate::chain_retired(dev, sw_old);

        // Healthy sibling and recreated chain recover cleanly; late old callback is ignored.
        let tear_sib = tearing.start(Some(sibling_src), t1).unwrap();
        tearing.finish(tear_sib, true, 5, t1);
        assert_eq!(tearing.read_for_connection(5, 5, sibling_src.chain, t1).unwrap().submit_sequence, tear_sib);

        let tear_new = tearing.start(Some(new_src), t1).unwrap();
        tearing.finish(tear_new, true, 5, t1);
        tearing.finish(tear_old, true, 5, t0);
        assert!(tearing.start(Some(old_src), t1).is_none());
        assert_eq!(tearing.read_for_connection(5, 5, new_src.chain, t1).unwrap().submit_sequence, tear_new);

        // Real capability check remains honest: unknown/unregistered chains never report supported.
        let caps = crate::half_rate::capabilities();
        assert!(!caps.iter().any(|c| c.chain_generation == old_src.chain && c.supported));
        assert!(!caps.iter().any(|c| c.chain_generation == new_src.chain && c.supported));
        let _ = sw_sibling;
    }
}
