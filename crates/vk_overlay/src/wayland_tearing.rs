//! Passive Wayland WSI evidence, not a tear-control object or a scanout receipt.
//! The implicit layer borrows application surfaces. It must never create a
//! tearing-control object on them, change their present modes, or turn this
//! observation into a successful setter. Ticket/scope authorization stays at ingress.
use crate::frame_pacing::{ACTIVE_WINDOW, ClockSample};
use crate::vk_abi::{
    VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_FIFO_RELAXED_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR,
    VK_PRESENT_MODE_MAILBOX_KHR,
};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{LazyLock, Mutex};
#[cfg(test)]
use std::time::Duration;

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
    active: usize,
    candidate: Option<(u64, Source, ClockSample)>,
    last: Option<(NativeModeWitness, Source, ClockSample)>,
    clock: Option<ClockSample>,
}

impl Tracker {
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

    fn start(&mut self, source: Option<Source>, at: ClockSample) -> Option<u64> {
        self.observe_clock(at);
        self.last = None;
        self.candidate = None;
        // Saturation is terminal: never recycle a sequence even at wraparound.
        let seq = self.last_sequence.checked_add(1)?;
        self.last_sequence = seq;
        if self.active == 0 {
            self.candidate = source
                .filter(|s| s.local != 0 && s.chain != 0)
                .map(|s| (seq, s, at));
        }
        self.active += 1;
        Some(seq)
    }

    fn finish(&mut self, sequence: u64, accepted: bool, current_local: u64, at: ClockSample) {
        self.observe_clock(at);
        self.active -= 1;
        if self.active != 0 {
            return;
        }
        let Some((seq, source, began)) = self.candidate.take() else { return };
        if seq != sequence || !accepted || current_local != source.local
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
        if self.candidate.is_some_and(|(_, s, _)| matches(&s)) {
            self.candidate = None;
        }
        if self.last.is_some_and(|(_, s, _)| matches(&s)) {
            self.last = None;
        }
    }

    fn read(&mut self, local: u64, chain: u64, at: ClockSample) -> Option<NativeModeWitness> {
        self.observe_clock(at);
        let (witness, _, accepted_at) = self.last?;
        if !at.continuous_age(accepted_at).is_some_and(|age| age < ACTIVE_WINDOW) {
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
        self.invalidate(|source| current == 0 || source.local != current);
        if current == 0 || requested != current {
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
    if let Ok(mut s) = TRACKER.lock() { s.invalidate(|v| v.chain == chain); }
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
}
