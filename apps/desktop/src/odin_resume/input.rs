//! Invalidate queued presses and repeat timers across a sleep boundary.
//! No polling thread. Each input source stamps the sample before it queues it.
use super::Action;
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Input(pub(super) watch::Receiver<InputStamp>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InputStamp {
    generation: u64,
    sleep_seq: u64,
    resume_seq: u64,
    // A clock-only wake has been positively detected, but recovery is
    // deliberately not emitted until the existing debounce window settles.
    clock_settling: bool,
    pub(super) action: Option<Action>,
    // Set only on the private copy taken immediately before an SDL sample.
    // The monitor watch and transition generation never carry this bit.
    sampled_before_output: bool,
}

impl InputStamp {
    /// Every boundary, including a disconnected monitor, retires the old
    /// generation. No action can opt out or enqueue an old repeat afterwards.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn invalidate(&mut self, action: Action) {
        self.generation = self.generation.wrapping_add(1);
        self.clock_settling = false;
        match action {
            Action::PrepareForSleep => self.sleep_seq = self.sleep_seq.wrapping_add(1),
            Action::Resume => self.resume_seq = self.resume_seq.wrapping_add(1),
            Action::MonitorLost | Action::Reconnected => {}
        }
        self.action = Some(action);
    }

    /// Retire input immediately on the *positive* clock-only wake observation.
    /// This is not a prepare edge or a settled resume. Preserve an already
    /// published prepare (including one the GUI has not consumed yet).
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn begin_clock_settle(&mut self) -> bool {
        if self.blocks_input() {
            return false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.clock_settling = true;
        self.action = None;
        true
    }

    pub(super) fn blocks_input(self) -> bool {
        self.clock_settling() || self.action.is_some_and(Action::preparing)
    }

    pub(super) fn clock_settling(self) -> bool {
        self.clock_settling
    }

    pub(super) fn sleep_seq(self) -> u64 {
        self.sleep_seq
    }

    pub(crate) fn is_action(self, action: Action) -> bool {
        self.action == Some(action)
    }

    fn needs_output(self) -> bool {
        matches!(self.action, Some(Action::Resume | Action::Reconnected))
    }

    fn boundary(mut self) -> Self {
        self.sampled_before_output = false;
        self
    }

    // An adjacent prepare/clock settle + wake can legitimately overtake
    // the reader. Older cycles cannot establish continuity for a new seat.
    fn accepts_baseline_from(self, prior: Self) -> bool {
        let prior = prior.boundary();
        let steps = self.generation.wrapping_sub(prior.generation);
        if self.boundary() == prior { return true; }
        if self.is_action(Action::Reconnected) || prior.is_action(Action::MonitorLost) {
            return false;
        }
        steps == 1 ||
            (steps == 2 && self.is_action(Action::Resume)
                && prior.resume_seq.wrapping_add(1) == self.resume_seq
                && (prior.sleep_seq == self.sleep_seq || prior.sleep_seq.wrapping_add(1) == self.sleep_seq)
                && !prior.is_action(Action::MonitorLost))
    }
}

// This is an input-only availability fence. It does not delay logind,
// request output changes, or turn a probe into a hardware receipt.
const OUTPUT_WITNESS_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Default)]
struct WakeOutputState {
    cleanup: Option<(InputStamp, std::time::Instant)>,
    ready: bool,
    known_not_ready: bool,
}

impl WakeOutputState {
    fn clean(&mut self, stamp: InputStamp, now: std::time::Instant) {
        if self.cleanup.is_none_or(|(old, _)| old != stamp) {
            *self = Self { cleanup: Some((stamp, now)), ..Default::default() };
        }
    }

    fn witness(&mut self, stamp: InputStamp, ready: bool, known_not_ready: bool) {
        if self.cleanup.is_some_and(|(current, _)| current == stamp) {
            self.ready |= ready;
            self.known_not_ready |= known_not_ready;
        }
    }

    fn permits(&self, stamp: InputStamp, now: std::time::Instant) -> bool {
        if stamp.blocks_input() { return false; }
        // Initial awake or MonitorLost retains the existing safe local exit.
        if !stamp.needs_output() { return true; }
        self.cleanup.is_some_and(|(current, since)| current == stamp
            && (self.ready || (!self.known_not_ready
                && now.saturating_duration_since(since) >= OUTPUT_WITNESS_BUDGET)))
    }
}

#[derive(Clone, Default)]
pub(crate) struct WakeInputGate(std::sync::Arc<std::sync::Mutex<WakeOutputState>>);

impl WakeInputGate {
    fn lock(&self) -> std::sync::MutexGuard<'_, WakeOutputState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn permits(&self, stamp: InputStamp) -> bool {
        self.lock().permits(stamp, std::time::Instant::now())
    }

    // Capture BEFORE the upstream service samples the pad. A pending sample
    // must remain a baseline even if output becomes ready before dequeue.
    pub(crate) fn capture(&self, input: &Input) -> InputStamp {
        let mut stamp = input.stamp();
        stamp.sampled_before_output = !self.permits(stamp);
        stamp
    }
}

// Per-reader continuity; neither an ancient frame nor a delayed old frame
// after a current sample can overwrite the new physical baseline.
#[derive(Default)]
pub(crate) struct WakeSampleTrack {
    current: InputStamp,
    last_raw: Option<InputStamp>,
    seen_current: bool,
}

impl WakeSampleTrack {
    // Return whether the previously observed physical inventory may remain.
    pub(crate) fn transition(&mut self, current: InputStamp) -> bool {
        let keep = self.last_raw.is_some_and(|old| current.accepts_baseline_from(old));
        if !keep { self.last_raw = None; }
        self.current = current;
        self.seen_current = false;
        keep
    }

    // Some(true) dispatch, Some(false) baseline only, None discard. Only a
    // current actual sample can lift a per-control release fence.
    pub(crate) fn observe(&mut self, published: InputStamp, dispatch_ready: bool) -> Option<bool> {
        let boundary = published.boundary();
        if boundary == self.current {
            self.last_raw = Some(boundary);
            self.seen_current = true;
            return Some(dispatch_ready && !published.sampled_before_output && !boundary.blocks_input());
        }
        if !self.seen_current && self.current.accepts_baseline_from(boundary)
            && self.last_raw.is_none_or(|old| boundary.accepts_baseline_from(old))
        {
            self.last_raw = Some(boundary);
            return Some(false);
        }
        None
    }
}

// The egui pointer reset does not clear its private touch-device state.
// Remember actual contacts per viewport and cancel, never click, at wake.
// A changed id or missing start is not a release for an old contact.
type TouchKey = (egui::TouchDeviceId, egui::TouchId);
#[derive(Clone, Default)]
struct WakeRawTouches {
    stamp: Option<InputStamp>,
    active: Vec<(TouchKey, egui::Pos2)>,
    fenced: Vec<TouchKey>,
    retired: bool,
    was_blocked: bool,
}

impl WakeRawTouches {
    fn filter(&mut self, stamp: InputStamp, blocked: bool, events: &mut Vec<egui::Event>) {
        use egui::{Event, TouchPhase};
        let changed = self.stamp.map_or(stamp != InputStamp::default(), |old| old != stamp);
        self.stamp = Some(stamp);
        let mut cancel = Vec::new();
        let closed = blocked && !self.was_blocked;
        self.was_blocked = blocked;
        if changed || closed {
            self.retired = true;
            for ((device_id, id), pos) in self.active.drain(..) {
                if !self.fenced.contains(&(device_id,id)) { self.fenced.push((device_id,id)); }
                cancel.push(Event::Touch { device_id, id, phase: TouchPhase::Cancel, pos, force: None });
            }
        }
        let mut retired_batch = !cancel.is_empty();
        events.retain(|event| {
            let Event::Touch { device_id, id, phase, pos, .. } = *event else { return true; };
            let key = (device_id,id);
            let ended = matches!(phase, TouchPhase::End | TouchPhase::Cancel);
            if blocked || self.fenced.contains(&key) {
                if ended {
                    self.fenced.retain(|old| *old != key);
                } else if !self.fenced.contains(&key) {
                    self.fenced.push(key);
                    cancel.push(Event::Touch { device_id, id, phase: TouchPhase::Cancel, pos, force: None });
                }
                retired_batch = true;
                return false;
            }
            if phase == TouchPhase::Start {
                self.active.retain(|(old,_)| *old != key);
                self.active.push((key,pos));
                return true;
            }
            if let Some((_, old_pos)) = self.active.iter_mut().find(|(old,_)| *old == key) {
                *old_pos = pos;
                if ended { self.active.retain(|(old,_)| *old != key); }
                return true;
            }
            if self.retired {
                // A touch already in progress when the native surface
                // resumes has no admissible new Start.
                if !ended { self.fenced.push(key); }
                cancel.push(Event::Touch { device_id, id, phase: TouchPhase::Cancel, pos, force: None });
                retired_batch = true;
                return false;
            }
            true
        });
        if retired_batch {
            // The projected primary pointer may correspond to any finger in
            // a multi-contact raw batch. Retire that projection together.
            events.retain(|e| !matches!(e, Event::PointerButton { .. } | Event::PointerMoved(_)));
            events.push(Event::PointerGone);
        }
        events.extend(cancel);
    }
}

impl Input {
    pub(crate) fn filter_wake_touches(ctx: &egui::Context, raw: &mut egui::RawInput, blocked: bool) {
        let Some(stamp) = Self::current_stamp(ctx) else { return; };
        let key = egui::Id::unique(("odin-resume-raw-touches", raw.viewport_id));
        let mut fence = ctx.data(|d| d.get_temp::<WakeRawTouches>(key)).unwrap_or_default();
        fence.filter(stamp, blocked, &mut raw.events);
        ctx.data_mut(|d| d.insert_temp(key, fence));
    }

    fn output_key() -> egui::Id {
        egui::Id::unique("odin-resume-input-output-gate")
    }

    pub(crate) fn install_output_gate(ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(Self::output_key(), WakeInputGate::default()));
    }

    pub(crate) fn output_gate(ctx: &egui::Context) -> Option<WakeInputGate> {
        ctx.data(|d| d.get_temp(Self::output_key()))
    }

    pub(crate) fn sample_track() -> WakeSampleTrack { WakeSampleTrack::default() }

    pub(crate) fn current_stamp(ctx: &egui::Context) -> Option<InputStamp> {
        ctx.data(|d| d.get_temp::<Self>(egui::Id::NULL)).map(|input| input.stamp())
    }

    // Watch read lock serializes against actual transition invalidation;
    // gate lock has no route/UI calls while held.
    pub(crate) fn output_cleanup(ctx: &egui::Context, stamp: InputStamp) {
        if let (Some(input), Some(gate)) = (ctx.data(|d| d.get_temp::<Self>(egui::Id::NULL)), Self::output_gate(ctx)) {
            let _ = input.if_current(stamp, || gate.lock().clean(stamp, std::time::Instant::now()));
        }
    }

    pub(crate) fn output_witness(ctx: &egui::Context, stamp: InputStamp, ready: bool, known_not_ready: bool) {
        if let (Some(input), Some(gate)) = (ctx.data(|d| d.get_temp::<Self>(egui::Id::NULL)), Self::output_gate(ctx)) {
            let _ = input.if_current(stamp, || gate.lock().witness(stamp, ready, known_not_ready));
        }
    }

    pub(crate) fn output_blocked(ctx: &egui::Context) -> bool {
        Self::current_stamp(ctx).zip(Self::output_gate(ctx)).is_some_and(|(stamp, gate)| !gate.permits(stamp))
    }

    // Queued native edges must belong to the generation sampled before enqueue
    // and cannot be carried over a blocked-output interval.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn queued_native_edge_current(ctx: &egui::Context, received: Option<InputStamp>) -> bool {
        let input = ctx.data(|d| d.get_temp::<Self>(egui::Id::NULL));
        match (input, received) {
            (None, None) => true,
            (Some(input), Some(stamp)) => Self::output_gate(ctx).is_some_and(|gate|
                input.if_current(stamp, || gate.permits(stamp)) == Some(true)),
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_pair() -> (Self, impl Fn(Action)) {
        let (tx, rx) = watch::channel(InputStamp::default());
        (Self(rx), move |action| tx.send_modify(|stamp| stamp.invalidate(action)))
    }

    pub(crate) fn receiver(&self) -> watch::Receiver<InputStamp> {
        self.0.clone()
    }

    pub(crate) fn stamp(&self) -> InputStamp {
        *self.0.borrow()
    }

    /// Accept only events from the current generation and never while
    /// preparing. On bus loss, allow fresh local navigation to exit safely.
    pub(crate) fn accepts(&self, stamp: InputStamp) -> bool {
        self.if_current(stamp, || ()).is_some()
    }

    /// Serialize only the nonblocking enqueue with invalidation. The UI can
    /// drain the previous generation after observing a change without a late
    /// repeat racing back into its queue. Never wake egui under this lock.
    pub(crate) fn if_current<T>(
        &self,
        stamp: InputStamp,
        enqueue: impl FnOnce() -> T,
    ) -> Option<T> {
        let current = self.0.borrow();
        if *current != stamp
            || stamp.blocks_input()
            || self.0.has_changed().is_err()
        {
            return None;
        }
        Some(enqueue())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_input_and_repeats_cannot_cross_a_sleep_boundary() {
        let (tx, rx) = watch::channel(InputStamp::default());
        let pad = Input(rx);
        let ui = pad.clone();
        let before = pad.stamp();
        assert!(ui.accepts(before));
        tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
        let held = pad.stamp();
        assert!(!ui.accepts(before));
        assert!(!ui.accepts(held));
        tx.send_modify(|s| s.invalidate(Action::Resume));
        let after = pad.stamp();
        assert!(ui.accepts(after));
        assert!(!ui.accepts(held));
        assert!(!ui.accepts(before));
        // The last action is again Resume, but another whole cycle elapsed.
        tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
        tx.send_modify(|s| s.invalidate(Action::Resume));
        assert!(!ui.accepts(after));
        assert!(ui.accepts(pad.stamp()));
    }

    #[test]
    fn w52_clock_settling_retires_enqueue_and_allows_only_fresh_settled_generation() {
        let (tx, rx) = watch::channel(InputStamp::default());
        let input = Input(rx);
        let before = input.stamp();
        assert!(input.accepts(before));
        assert!(tx.send_if_modified(InputStamp::begin_clock_settle));
        let settling = input.stamp();
        assert_ne!(before, settling);
        assert!(settling.blocks_input());
        assert!(settling.clock_settling());
        assert!(settling.action.is_none());
        assert!(!input.accepts(before));
        assert!(!input.accepts(settling));
        assert!(!tx.send_if_modified(InputStamp::begin_clock_settle));
        assert_eq!(input.stamp(), settling);
        tx.send_modify(|s| s.invalidate(Action::Resume));
        let wake = input.stamp();
        assert!(!wake.clock_settling());
        assert!(input.accepts(wake));
        assert!(!input.accepts(settling));
        assert!(!input.accepts(before));
        // A true prepare must not be overwritten by an input-only stamp.
        tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
        let prepare = input.stamp();
        assert!(!tx.send_if_modified(InputStamp::begin_clock_settle));
        assert_eq!(prepare, input.stamp());
        assert_eq!(prepare.action, Some(Action::PrepareForSleep));
        assert!(!prepare.clock_settling());
        assert!(!input.accepts(prepare));
        tx.send_modify(|s| s.invalidate(Action::MonitorLost));
        assert!(input.accepts(input.stamp()));
        assert!(!input.accepts(wake));
        assert!(!input.accepts(prepare));
    }

    #[test]
    fn all_four_boundaries_retire_the_actual_enqueue_stamp() {
        let (input, transition) = Input::test_pair();
        for action in [Action::PrepareForSleep, Action::MonitorLost, Action::Reconnected, Action::Resume] {
            let queued = input.stamp();
            transition(action);
            assert_ne!(queued, input.stamp());
            assert_eq!(input.if_current(queued, || panic!("stale button or repeat escaped")), None::<()>);
            let fresh = input.if_current(input.stamp(), || ());
            assert_eq!(fresh.is_some(), action != Action::PrepareForSleep);
        }
    }

    #[test]
    fn losing_logind_discards_stale_input_but_preserves_local_exit() {
        let (tx, rx) = watch::channel(InputStamp::default());
        let input = Input(rx);
        let before = input.stamp();
        tx.send_modify(|s| s.invalidate(Action::MonitorLost));
        let fresh = input.stamp();
        assert!(!input.accepts(before));
        assert!(input.accepts(fresh));
        tx.send_modify(|s| s.invalidate(Action::Reconnected));
        assert!(!input.accepts(fresh));
        let current = input.stamp();
        drop(tx);
        assert!(!input.accepts(current));
    }
    #[test]
    fn w52_wake_output_gate_retires_pre_ready_queued_samples_and_old_reports() {
        let at = std::time::Instant::now();
        let mut stamp = InputStamp::default();
        let mut output = WakeOutputState::default();
        let mut reader = WakeSampleTrack::default();
        assert_eq!(reader.observe(stamp, true), Some(true));
        stamp.invalidate(Action::PrepareForSleep);
        let sleep = stamp;
        stamp.invalidate(Action::Resume);
        let wake = stamp;
        assert!(reader.transition(wake));
        assert!(!output.permits(wake, at));
        output.clean(wake, at);
        let mut queued = wake;
        queued.sampled_before_output = true;
        output.witness(wake, true, false);
        assert!(output.permits(wake, at));
        assert_eq!(reader.observe(queued, true), Some(false));
        assert_eq!(reader.observe(sleep, true), None);
        assert_eq!(reader.observe(wake, true), Some(true));
        stamp.invalidate(Action::PrepareForSleep);
        stamp.invalidate(Action::Resume);
        let second = stamp;
        assert!(reader.transition(second));
        output.clean(second, at);
        output.witness(wake, true, false);
        assert!(!output.permits(second, at));
        output.witness(second, true, false);
        assert_eq!(reader.observe(second, true), Some(true));
    }

    #[test]
    fn w52_wake_output_gate_no_sample_is_not_permanent_and_known_negative_needs_witness() {
        let at = std::time::Instant::now();
        let mut stamp = InputStamp::default();
        let mut output = WakeOutputState::default();
        stamp.invalidate(Action::Resume);
        assert!(!output.permits(stamp, at + OUTPUT_WITNESS_BUDGET));
        output.clean(stamp, at);
        assert!(!output.permits(stamp, at));
        assert!(output.permits(stamp, at + OUTPUT_WITNESS_BUDGET));
        stamp.invalidate(Action::PrepareForSleep);
        stamp.invalidate(Action::Resume);
        output.clean(stamp, at);
        output.witness(stamp, false, true);
        assert!(!output.permits(stamp, at + OUTPUT_WITNESS_BUDGET));
        output.witness(stamp, true, false);
        assert!(output.permits(stamp, at));
        stamp.invalidate(Action::MonitorLost);
        assert!(output.permits(stamp, at));
    }

    #[test]
    fn w52_wake_native_contacts_cancel_old_multitouch_and_admit_new_start() {
        use egui::{Event, TouchPhase, PointerButton, TouchDeviceId, TouchId};
        let touch = |id, phase| Event::Touch { device_id: TouchDeviceId(1),
            id: TouchId(id), phase, pos: egui::pos2(10.0, 20.0), force: None };
        let pointer = || Event::PointerButton { pos: egui::pos2(10.0,20.0),
            button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE };
        let mut fence = WakeRawTouches::default();
        let mut stamp = InputStamp::default();
        let mut events = vec![touch(1, TouchPhase::Start),touch(2, TouchPhase::Start),pointer()];
        fence.filter(stamp, false, &mut events);
        assert_eq!(events.len(), 3);
        stamp.invalidate(Action::PrepareForSleep);
        events.clear();
        fence.filter(stamp, true, &mut events);
        assert_eq!(events.iter().filter(|e| matches!(e, Event::Touch { phase: TouchPhase::Cancel, .. })).count(), 2);
        stamp.invalidate(Action::Resume);
        events = vec![touch(1, TouchPhase::Move),touch(2, TouchPhase::Move),pointer()];
        fence.filter(stamp, false, &mut events);
        assert!(events.iter().all(|e| matches!(e, Event::PointerGone)));
        events = vec![touch(1, TouchPhase::End),touch(2, TouchPhase::End),pointer()];
        fence.filter(stamp, false, &mut events);
        assert!(events.iter().all(|e| matches!(e, Event::PointerGone)));
        events = vec![touch(1, TouchPhase::Start),pointer()];
        fence.filter(stamp, false, &mut events);
        assert_eq!(events.len(), 2);
        assert!(events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. })));
        events = vec![touch(99, TouchPhase::Move),pointer()];
        fence.filter(stamp, false, &mut events);
        assert!(events.iter().all(|e| matches!(e, Event::PointerGone | Event::Touch { phase: TouchPhase::Cancel, .. })));
        assert!(events.iter().any(|e| matches!(e, Event::Touch { id: TouchId(99), phase: TouchPhase::Cancel, .. })));
    }

    #[test]
    fn w52_rapid_cycles_do_not_reseed_current_pad_from_ancient_generation() {
        let mut stamp = InputStamp::default();
        let old = stamp;
        let mut reader = WakeSampleTrack::default();
        assert_eq!(reader.observe(old, true), Some(true));
        for _ in 0..2 {
            stamp.invalidate(Action::PrepareForSleep);
            stamp.invalidate(Action::Resume);
        }
        assert!(!reader.transition(stamp));
        assert_eq!(reader.observe(old, true), None);
        assert_eq!(reader.observe(stamp, false), Some(false));
        assert_eq!(reader.observe(old, true), None);
        assert_eq!(reader.observe(stamp, true), Some(true));
    }

    #[test]
    fn w52_m27r_consecutive_second_suspend_blocks_prepare_and_admits_first_real_wake2_sample() {
        let at = std::time::Instant::now();
        let mut stamp = InputStamp::default();
        let mut output = WakeOutputState::default();
        let mut reader = WakeSampleTrack::default();
        let mut overtaken = WakeSampleTrack::default();
        assert_eq!(reader.observe(stamp, true), Some(true));
        assert_eq!(overtaken.observe(stamp, true), Some(true));

        // Cycle 1: sleep -> wake, pre-ready sample arrives before output witness.
        stamp.invalidate(Action::PrepareForSleep);
        let sleep1 = stamp;
        assert!(reader.transition(sleep1));
        assert_eq!(reader.observe(sleep1, true), Some(false), "blocking PrepareForSleep stamp must never dispatch");
        assert!(overtaken.transition(sleep1));
        assert_eq!(overtaken.observe(sleep1, true), Some(false));
        stamp.invalidate(Action::Resume);
        let wake1 = stamp;
        assert!(reader.transition(wake1));
        assert!(overtaken.transition(wake1));
        output.clean(wake1, at);
        let mut wake1_pre_ready = wake1;
        wake1_pre_ready.sampled_before_output = true;
        assert_eq!(reader.observe(wake1_pre_ready, true), Some(false));
        assert_eq!(overtaken.observe(wake1_pre_ready, true), Some(false));

        // Consecutive second suspend before Wake #1 output becomes ready.
        stamp.invalidate(Action::PrepareForSleep);
        let sleep2 = stamp;
        assert!(reader.transition(sleep2));
        assert_eq!(reader.observe(sleep2, true), Some(false), "blocking second PrepareForSleep stamp must never dispatch");
        stamp.invalidate(Action::Resume);
        let wake2 = stamp;
        assert!(reader.transition(wake2), "baseline from observed sleep2 sample stays continuous");
        assert!(overtaken.transition(wake2), "baseline from Wake #1 pre-ready sample stays continuous when sleep2 overtakes reader");
        output.clean(wake2, at);
        output.witness(wake1, true, false);
        assert!(!output.permits(wake2, at), "stale Wake #1 witness cannot open Wake #2");
        output.witness(wake2, true, false);
        assert!(output.permits(wake2, at));

        // Path A (reader already observed a newer sleep2 sample):
        // an older Wake #1 sample must be discarded rather than regressing the sleep2 baseline;
        // a delayed sleep2 sample can only baseline, never dispatch; Wake #2 first real sample dispatches.
        assert_eq!(reader.observe(wake1, true), None);
        assert_eq!(reader.observe(sleep2, true), Some(false));
        assert_eq!(reader.observe(wake2, true), Some(true));
        // Once a Wake #2 sample is observed, any even later sleep2 or Wake #1 sample is discarded.
        assert_eq!(reader.observe(sleep2, true), None);
        assert_eq!(reader.observe(wake1, true), None);

        // Path B (sleep2 + wake2 overtook reader before any sleep2 sample was observed):
        // delayed Wake #1 and then delayed sleep2 samples can only baseline in order;
        // once sleep2 is observed an older Wake #1 sample is discarded, and Wake #2 first real sample dispatches.
        assert_eq!(overtaken.observe(wake1, true), Some(false));
        assert_eq!(overtaken.observe(sleep2, true), Some(false));
        assert_eq!(overtaken.observe(wake1, true), None);
        assert_eq!(overtaken.observe(wake2, true), Some(true));
        // Once a Wake #2 sample is observed, any even later sleep2 or Wake #1 sample is discarded.
        assert_eq!(overtaken.observe(sleep2, true), None);
        assert_eq!(overtaken.observe(wake1, true), None);
    }

}

#[cfg(test)]
#[test]
fn w52_queued_native_media_cannot_cross_wake_or_output_witness() {
    let ctx = egui::Context::default();
    assert!(Input::queued_native_edge_current(&ctx, None));
    let (input, publish) = Input::test_pair();
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, input.clone()));
    Input::install_output_gate(&ctx);
    let allows = |stamp| Input::queued_native_edge_current(&ctx, stamp);
    let old = Input::current_stamp(&ctx);
    assert!(allows(old));
    assert!(!allows(None));

    publish(Action::PrepareForSleep);
    assert!(!allows(old));
    assert!(!allows(Input::current_stamp(&ctx)));
    publish(Action::Resume);
    let wake = input.stamp();
    Input::output_cleanup(&ctx, wake);
    assert!(!allows(Some(wake)), "no fresh output witness yet");
    Input::output_witness(&ctx, wake, true, false);
    assert!(allows(Some(wake)));
    assert!(!allows(old), "the old media edge must not replay after wake");

    publish(Action::MonitorLost);
    publish(Action::Reconnected);
    let next = input.stamp();
    Input::output_cleanup(&ctx, next);
    assert!(!allows(Some(wake)));
    assert!(!allows(Some(next)));
    Input::output_witness(&ctx, next, true, false);
    assert!(allows(Some(next)));
    assert!(!allows(Some(wake)), "reconnect must retire old edge tickets");
}
