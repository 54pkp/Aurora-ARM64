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
// Remember actual contacts, pointer buttons, and post-boundary keys per viewport
// and cancel, never click or repeat, at wake. A changed id or missing start is
// not a release for an old contact, while an unblocked fresh Start/down after a
// lost sleep-time release is admitted immediately.
type TouchKey = (egui::TouchDeviceId, egui::TouchId);
#[derive(Clone, Default)]
struct WakeRawTouches {
    stamp: Option<InputStamp>,
    active: Vec<(TouchKey, egui::Pos2)>,
    fenced: Vec<TouchKey>,
    active_keys: Vec<egui::Key>,
    active_pointer_buttons: Vec<egui::PointerButton>,
    fenced_pointer_buttons: Vec<egui::PointerButton>,
    retired: bool,
    was_blocked: bool,
}

impl WakeRawTouches {
    fn filter(&mut self, stamp: InputStamp, blocked: bool, events: &mut Vec<egui::Event>) {
        use egui::{Event, TouchPhase};
        let changed = self.stamp.map_or(stamp != InputStamp::default(), |old| old != stamp);
        self.stamp = Some(stamp);
        let mut cancel = Vec::new();
        let mut cancelled_keys = Vec::new();
        let closed = blocked && !self.was_blocked;
        self.was_blocked = blocked;
        let mut had_active_pointer = false;
        if changed || closed {
            self.retired = true;
            self.active_keys.clear();
            for ((device_id, id), pos) in self.active.drain(..) {
                let key = (device_id, id);
                if !self.fenced.contains(&key) { self.fenced.push(key); }
                if !cancelled_keys.contains(&key) { cancelled_keys.push(key); }
                cancel.push(Event::Touch { device_id, id, phase: TouchPhase::Cancel, pos, force: None });
            }
            for button in self.active_pointer_buttons.drain(..) {
                if !self.fenced_pointer_buttons.contains(&button) {
                    self.fenced_pointer_buttons.push(button);
                }
                had_active_pointer = true;
            }
        }
        let mut retired_batch = !cancel.is_empty() || had_active_pointer;
        let mut drop_repeat_text = false;
        events.retain(|event| {
            match event {
                Event::Touch { device_id, id, phase, pos, .. } => {
                    let (device_id, id, phase, pos) = (*device_id, *id, *phase, *pos);
                    drop_repeat_text = false;
                    let key = (device_id, id);
                    let ended = matches!(phase, TouchPhase::End | TouchPhase::Cancel);
                    // A fresh Wayland wl_touch.down while unblocked cannot be a still-held
                    // pre-sleep contact (which emits Move/End); it arrives when End was lost
                    // across suspend/disconnect and the slot ID was reused.
                    if !blocked && phase == TouchPhase::Start && !cancelled_keys.contains(&key) {
                        self.fenced.retain(|old| *old != key);
                        self.active.retain(|(old, _)| *old != key);
                        self.active.push((key, pos));
                        return true;
                    }
                    if blocked || self.fenced.contains(&key) {
                        if ended {
                            self.fenced.retain(|old| *old != key);
                        } else if !self.fenced.contains(&key) {
                            self.fenced.push(key);
                            cancelled_keys.push(key);
                            cancel.push(Event::Touch { device_id, id, phase: TouchPhase::Cancel, pos, force: None });
                        }
                        retired_batch = true;
                        return false;
                    }
                    if let Some((_, old_pos)) = self.active.iter_mut().find(|(old, _)| *old == key) {
                        *old_pos = pos;
                        if ended { self.active.retain(|(old, _)| *old != key); }
                        return true;
                    }
                    if self.retired {
                        // A touch already in progress when the native surface
                        // resumes has no admissible new Start.
                        if !ended { self.fenced.push(key); }
                        if !cancelled_keys.contains(&key) { cancelled_keys.push(key); }
                        cancel.push(Event::Touch { device_id, id, phase: TouchPhase::Cancel, pos, force: None });
                        retired_batch = true;
                        return false;
                    }
                    true
                }
                Event::Key { key, pressed, repeat, .. } => {
                    let (key, pressed, repeat) = (*key, *pressed, *repeat);
                    drop_repeat_text = false;
                    if blocked {
                        if !pressed {
                            self.active_keys.retain(|k| *k != key);
                        }
                        return false;
                    }
                    if pressed {
                        if repeat {
                            if self.retired && !self.active_keys.contains(&key) {
                                drop_repeat_text = true;
                                return false;
                            }
                            true
                        } else {
                            if !self.active_keys.contains(&key) {
                                self.active_keys.push(key);
                            }
                            true
                        }
                    } else {
                        self.active_keys.retain(|k| *k != key);
                        true
                    }
                }
                Event::Text(_) => {
                    if blocked {
                        return false;
                    }
                    if drop_repeat_text {
                        drop_repeat_text = false;
                        return false;
                    }
                    true
                }
                _ => {
                    drop_repeat_text = false;
                    true
                }
            }
        });
        if retired_batch || blocked {
            // winit projects touch only as Primary, movement, and Gone.
            // A non-primary mouse edge in an already-open viewport is independent,
            // but still needs a fresh down in this viewport before release.
            // A matching Ready can open this same stamp just before raw
            // input. An unrelated fresh non-primary down needs no empty frame.
            let preserve_non_primary = retired_batch && !blocked && !changed;
            let mut had_pointer = false;
            let mut admitted_non_primary = false;
            events.retain(|event| match event {
                Event::PointerButton { button, pressed, .. } => {
                    let (button, pressed) = (*button, *pressed);
                    if preserve_non_primary && button != egui::PointerButton::Primary {
                        let admitted = self.track_ready_pointer_button(button, pressed);
                        admitted_non_primary |= admitted;
                        return admitted;
                    }

                    had_pointer = true;
                    self.active_pointer_buttons.retain(|b| *b != button);
                    if pressed {
                        if !self.fenced_pointer_buttons.contains(&button) {
                            self.fenced_pointer_buttons.push(button);
                        }
                    } else {
                        self.fenced_pointer_buttons.retain(|b| *b != button);
                    }
                    false
                }
                Event::PointerMoved(_) => {
                    // There is no reliable source tag on a projected move.
                    had_pointer = true;
                    false
                }
                _ => true,
            });
            if admitted_non_primary {
                // Retire the ambiguous position before the fresh button sets
                // its own position; do not erase the admitted mouse position.
                events.insert(0, Event::PointerGone);
            } else if (retired_batch || had_pointer)
                && !(preserve_non_primary
                    && self.active_pointer_buttons.iter().any(|button| *button != egui::PointerButton::Primary))
            {
                // An ambiguous touch-only move must not cancel a currently
                // held independent mouse button in egui.
                events.push(Event::PointerGone);
            }
        } else {
            let mut pointer_retired = false;
            events.retain(|event| {
                let Event::PointerButton { button, pressed, .. } = event else { return true; };
                let admitted = self.track_ready_pointer_button(*button, *pressed);
                pointer_retired |= !admitted;
                admitted
            });
            if pointer_retired
                && !events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. }))
            {
                events.push(Event::PointerGone);
            }
        }
        events.extend(cancel);
    }

    fn track_ready_pointer_button(&mut self, button: egui::PointerButton, pressed: bool) -> bool {
        if pressed {
            self.fenced_pointer_buttons.retain(|b| *b != button);
            if !self.active_pointer_buttons.contains(&button) {
                self.active_pointer_buttons.push(button);
            }
            true
        } else if self.fenced_pointer_buttons.contains(&button) {
            self.fenced_pointer_buttons.retain(|b| *b != button);
            false
        } else if self.active_pointer_buttons.contains(&button) {
            self.active_pointer_buttons.retain(|b| *b != button);
            true
        } else {
            !self.retired
        }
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
    fn w53_wake_late_touch_does_not_consume_fresh_secondary() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        let (tx, rx) = watch::channel(InputStamp::default());
        ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, Input(rx)));
        Input::install_output_gate(&ctx);

        let touch_pos = egui::pos2(24.0, 48.0);
        let card_pos = egui::pos2(140.0, 100.0);
        let card = egui::Rect::from_center_size(card_pos, egui::vec2(80.0, 60.0));
        let touch = |id, phase| Event::Touch {
            device_id: TouchDeviceId(7),
            id: TouchId(id),
            phase,
            pos: touch_pos,
            force: None,
        };
        let button = |button, pressed| Event::PointerButton {
            button,
            pressed,
            pos: card_pos,
            modifiers: Modifiers::NONE,
        };
        let secondary = |pressed| button(PointerButton::Secondary, pressed);
        let primary = |pressed| button(PointerButton::Primary, pressed);
        let frame = |events| {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 240.0),
                )),
                events,
                ..Default::default()
            };
            Input::filter_wake_touches(&ctx, &mut raw, Input::output_blocked(&ctx));
            let filtered = raw.events.clone();
            let mut clicks = (false, false);
            let mut out = ctx.run_ui(raw, |ui| {
                let response = ui.interact(card, egui::Id::new("wake-secondary-card"), egui::Sense::click());
                clicks = (response.clicked_by(PointerButton::Primary), response.secondary_clicked());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (filtered, clicks)
        };

        assert_eq!(
            frame(vec![touch(1, TouchPhase::Start), touch(2, TouchPhase::Start)]).1,
            (false, false)
        );
        tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
        assert!(Input::output_blocked(&ctx));
        assert_eq!(frame(vec![]).1, (false, false));
        tx.send_modify(|s| s.invalidate(Action::Resume));
        let wake = Input::current_stamp(&ctx).unwrap();
        Input::output_cleanup(&ctx, wake);
        assert!(Input::output_blocked(&ctx));
        let (blocked, clicks) = frame(vec![secondary(true), secondary(false)]);
        assert!(blocked.iter().all(|e| matches!(e, Event::PointerGone)));
        assert_eq!(clicks, (false, false));
        Input::output_witness(&ctx, wake, true, false);
        assert!(!Input::output_blocked(&ctx));
        assert_eq!(frame(vec![]).1, (false, false));

        // Backend projection: Touch End, ambiguous Primary release, Gone.
        // A complete independent right click in the same batch must fire once.
        let (end, clicks) = frame(vec![
            touch(1, TouchPhase::End),
            primary(false),
            Event::PointerGone,
            primary(true),
            secondary(true),
            secondary(false),
        ]);
        assert!(end.iter().all(|e| matches!(
            e,
            Event::PointerGone | Event::PointerButton { button: PointerButton::Secondary, .. }
        )));
        assert_eq!(clicks, (false, true));
        assert_eq!(frame(vec![primary(false), secondary(false)]).1, (false, false));

        let (moved, clicks) = frame(vec![
            touch(2, TouchPhase::Move),
            Event::PointerMoved(touch_pos),
            secondary(true),
        ]);
        assert!(moved.contains(&secondary(true)));
        assert!(!moved.iter().any(|e| matches!(e, Event::PointerMoved(_) | Event::Touch { phase: TouchPhase::Move, .. })));
        assert_eq!(clicks, (false, false));

        let (old_only, clicks) = frame(vec![
            touch(2, TouchPhase::Move),
            Event::PointerMoved(touch_pos),
        ]);
        assert!(old_only.is_empty(), "the old touch must not clear the held mouse position");
        assert_eq!(clicks, (false, false));

        // Another viewport cannot borrow the root's fresh press witness.
        let mut other = egui::RawInput {
            viewport_id: egui::ViewportId::from_hash_of("other-wake-viewport"),
            events: vec![touch(2, TouchPhase::Move), secondary(false)],
            ..Default::default()
        };
        Input::filter_wake_touches(&ctx, &mut other, Input::output_blocked(&ctx));
        assert!(!other.events.contains(&secondary(false)));
        assert_eq!(
            frame(vec![touch(2, TouchPhase::Move), secondary(false)]).1,
            (false, true)
        );
        assert_eq!(frame(vec![touch(2, TouchPhase::End), secondary(false)]).1, (false, false));
        assert_eq!(frame(vec![]).1, (false, false));

        // A new generation must still fence held/right-button tails.
        assert_eq!(frame(vec![secondary(true)]).1, (false, false));
        tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
        let (sleep, clicks) = frame(vec![touch(2, TouchPhase::Move), secondary(false)]);
        assert!(!sleep.contains(&secondary(false)));
        assert_eq!(clicks, (false, false));
        tx.send_modify(|s| s.invalidate(Action::Resume));
        let wake2 = Input::current_stamp(&ctx).unwrap();
        Input::output_cleanup(&ctx, wake2);
        Input::output_witness(&ctx, wake, true, false);
        assert!(Input::output_blocked(&ctx));
        let (next, clicks) = frame(vec![touch(2, TouchPhase::End), secondary(true), secondary(false)]);
        assert!(!next.contains(&secondary(true)) && !next.contains(&secondary(false)));
        assert_eq!(clicks, (false, false));
    }


    #[test]
    fn w53_m43j_retired_touch_cannot_consume_new_mouse_navigation() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        for mouse in [PointerButton::Middle, PointerButton::Extra1, PointerButton::Extra2] {
            let ctx = egui::Context::default();
            let mut fence = WakeRawTouches::default();
            let mut stamp = InputStamp::default();
            let pos = egui::pos2(20.0, 32.0);
            let touch = |phase| Event::Touch {
                device_id: TouchDeviceId(7),
                id: TouchId(23),
                phase,
                pos,
                force: None,
            };
            let button = |button, pressed| Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let mut frame = |stamp, blocked, mut events: Vec<Event>| {
                fence.filter(stamp, blocked, &mut events);
                let delivered = events.clone();
                let raw = egui::RawInput { events, ..Default::default() };
                let mut observed = (false, false, false);
                let mut output = ctx.run_ui(raw, |ui| {
                    observed = ui.ctx().input(|input| (
                        input.pointer.button_pressed(mouse),
                        input.pointer.button_released(mouse),
                        input.pointer.button_pressed(PointerButton::Primary),
                    ));
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                (delivered, observed)
            };

            frame(stamp, false, vec![touch(TouchPhase::Start)]);
            stamp.invalidate(Action::PrepareForSleep);
            let (sleep, _) = frame(stamp, true, vec![button(mouse, true)]);
            assert!(!sleep.contains(&button(mouse, true)));
            stamp.invalidate(Action::Resume);
            let (pre_ready, _) = frame(stamp, true, vec![button(mouse, false)]);
            assert!(!pre_ready.contains(&button(mouse, false)));
            frame(stamp, false, vec![]);
            let (orphan, _) = frame(stamp, false, vec![touch(TouchPhase::Move), button(mouse, false)]);
            assert!(!orphan.contains(&button(mouse, false)));

            // A current mouse navigation input must survive an unrelated
            // retired contact and its ambiguous primary projection in this batch.
            let (fresh, observed) = frame(stamp, false, vec![
                touch(TouchPhase::Move),
                Event::PointerMoved(pos),
                button(PointerButton::Primary, true),
                button(mouse, true),
            ]);
            assert!(fresh.contains(&button(mouse, true)), "{mouse:?} down lost");
            assert!(!fresh.iter().any(|ev| matches!(ev, Event::PointerMoved(_)
                | Event::PointerButton { button: PointerButton::Primary, .. })));
            assert_eq!(observed, (true, false, false));

            let (held, _) = frame(stamp, false, vec![touch(TouchPhase::Move), Event::PointerMoved(pos)]);
            assert!(held.is_empty(), "a stale touch must not clear the current mouse position");
            let (up, observed) = frame(stamp, false, vec![
                touch(TouchPhase::End),
                button(PointerButton::Primary, false),
                button(mouse, false),
            ]);
            assert!(up.contains(&button(mouse, false)), "{mouse:?} up lost");
            assert!(!up.contains(&button(PointerButton::Primary, false)));
            assert_eq!(observed, (false, true, false));
            let (duplicate, _) = frame(stamp, false, vec![button(mouse, false)]);
            assert!(!duplicate.contains(&button(mouse, false)));

            frame(stamp, false, vec![button(mouse, true)]);
            stamp.invalidate(Action::PrepareForSleep);
            frame(stamp, true, vec![]);
            stamp.invalidate(Action::Resume);
            frame(stamp, false, vec![]);
            let (late_up, _) = frame(stamp, false, vec![button(mouse, false)]);
            assert!(!late_up.contains(&button(mouse, false)));
            let (next_down, _) = frame(stamp, false, vec![button(mouse, true)]);
            assert!(next_down.contains(&button(mouse, true)));
        }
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

    #[test]
    fn w52_m28o_wayland_session_multi_cycle_touch_keyboard_pointer_source_switches() {
        use egui::{Event, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        let (tx, rx) = watch::channel(InputStamp::default());
        let input = Input(rx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, input.clone()));
        Input::install_output_gate(&ctx);
        let gate = Input::output_gate(&ctx).unwrap();
        let mut pad_track = Input::sample_track();
        assert_eq!(pad_track.observe(gate.capture(&input), true), Some(true));

        let key_ev = |key, pressed, repeat| Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
        };
        let touch_ev = |id, phase| Event::Touch {
            device_id: TouchDeviceId(1),
            id: TouchId(id),
            phase,
            pos: egui::pos2(24.0, 48.0),
            force: None,
        };
        let ptr_ev = |button, pressed| Event::PointerButton {
            pos: egui::pos2(24.0, 48.0),
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let filter_raw = |events: Vec<Event>| -> Vec<Event> {
            let mut raw = egui::RawInput {
                events,
                ..Default::default()
            };
            Input::filter_wake_touches(&ctx, &mut raw, Input::output_blocked(&ctx));
            raw.events
        };

        for cycle in 0..5 {
            let pre_sleep_media = Input::current_stamp(&ctx);
            assert!(Input::queued_native_edge_current(&ctx, pre_sleep_media));

            // Pre-sleep active inputs across touch, keyboard, and pointer.
            let pre_events = filter_raw(vec![
                touch_ev(0, TouchPhase::Start),
                touch_ev(1, TouchPhase::Start),
                ptr_ev(PointerButton::Primary, true),
                key_ev(Key::ArrowDown, true, false),
                key_ev(Key::A, true, false),
                Event::Text("a".into()),
            ]);
            assert_eq!(pre_events.len(), 6);

            // Exercise normal suspend, clock-settle wake, monitor gap reconnect, and reconnect-during-sleep.
            let prev_wake = input.stamp();
            match cycle % 4 {
                0 => {
                    tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
                    let sleep_cancel = filter_raw(vec![
                        key_ev(Key::Enter, true, false),
                        Event::Text("x".into()),
                    ]);
                    assert_eq!(
                        sleep_cancel
                            .iter()
                            .filter(|e| matches!(e, Event::Touch { phase: TouchPhase::Cancel, .. }))
                            .count(),
                        2
                    );
                    assert!(sleep_cancel.iter().all(|e| !matches!(e, Event::Key { .. } | Event::Text(_))));
                    tx.send_modify(|s| s.invalidate(Action::Resume));
                }
                1 => {
                    assert!(tx.send_if_modified(InputStamp::begin_clock_settle));
                    assert!(Input::output_blocked(&ctx));
                    let _ = filter_raw(vec![]);
                    tx.send_modify(|s| s.invalidate(Action::Resume));
                }
                2 => {
                    tx.send_modify(|s| s.invalidate(Action::MonitorLost));
                    assert!(!Input::output_blocked(&ctx), "MonitorLost must preserve local exit");
                    let _ = filter_raw(vec![]);
                    tx.send_modify(|s| s.invalidate(Action::Reconnected));
                }
                _ => {
                    tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
                    let _ = filter_raw(vec![]);
                    tx.send_modify(|s| s.invalidate(Action::MonitorLost));
                    let _ = filter_raw(vec![]);
                    tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
                    let _ = filter_raw(vec![]);
                    tx.send_modify(|s| s.invalidate(Action::Resume));
                }
            }

            let wake = input.stamp();
            let _ = pad_track.transition(wake);
            let pre_ready_pad = gate.capture(&input);
            assert!(Input::output_blocked(&ctx));
            Input::output_cleanup(&ctx, wake);
            // Stale witness from previous generation cannot open this wake gate.
            Input::output_witness(&ctx, prev_wake, true, false);
            assert!(Input::output_blocked(&ctx));
            assert!(!Input::queued_native_edge_current(&ctx, pre_sleep_media));
            assert!(!Input::queued_native_edge_current(&ctx, Some(pre_ready_pad)));

            // Drain while output is still blocked: pre-ready events must not leak.
            let blocked_out = filter_raw(vec![
                key_ev(Key::Space, true, false),
                Event::Text(" ".into()),
                ptr_ev(PointerButton::Secondary, true),
            ]);
            assert!(blocked_out.iter().all(|e| matches!(e, Event::PointerGone)));

            // Open output witness and verify duplicate cleanup/negative witness never re-blocks.
            Input::output_witness(&ctx, wake, true, false);
            Input::output_cleanup(&ctx, wake);
            Input::output_witness(&ctx, wake, false, true);
            assert!(!Input::output_blocked(&ctx));

            // 1. Stuck keyboard repeats + paired Text from before sleep MUST be dropped (no stuck/dup input).
            let stale_repeat = filter_raw(vec![
                key_ev(Key::ArrowDown, true, true),
                key_ev(Key::A, true, true),
                Event::Text("a".into()),
                key_ev(Key::Space, true, true),
                Event::Text(" ".into()),
            ]);
            assert!(stale_repeat.is_empty(), "cycle {cycle}: pre-sleep/blocked key repeats leaked: {stale_repeat:?}");

            // 2. First fresh keyboard press + Text MUST NOT be dropped, and its subsequent repeat works.
            let first_key = filter_raw(vec![
                key_ev(Key::Escape, true, false),
                key_ev(Key::B, true, false),
                Event::Text("b".into()),
            ]);
            assert_eq!(first_key.len(), 3, "cycle {cycle}: first fresh post-wake key dropped");
            let fresh_repeat = filter_raw(vec![
                key_ev(Key::B, true, true),
                Event::Text("b".into()),
                Event::Text("ime".into()),
            ]);
            assert_eq!(fresh_repeat.len(), 3, "cycle {cycle}: fresh key repeat or IME text dropped");
            let _ = filter_raw(vec![
                key_ev(Key::Escape, false, false),
                key_ev(Key::B, false, false),
            ]);

            // 3. Touch id=0 lifted during sleep (no End delivered): first post-wake Start MUST NOT be dropped!
            let first_tap = filter_raw(vec![
                touch_ev(0, TouchPhase::Start),
                ptr_ev(PointerButton::Primary, true),
            ]);
            assert_eq!(first_tap.len(), 2, "cycle {cycle}: first post-wake tap swallowed after lost End");
            assert!(first_tap.iter().any(|e| matches!(e, Event::Touch { id: TouchId(0), phase: TouchPhase::Start, .. })));
            assert!(first_tap.iter().any(|e| matches!(e, Event::PointerButton { button: PointerButton::Primary, pressed: true, .. })));
            let first_tap_up = filter_raw(vec![
                touch_ev(0, TouchPhase::End),
                ptr_ev(PointerButton::Primary, false),
            ]);
            assert_eq!(first_tap_up.len(), 2);

            // 4. Touch id=1 stayed held across sleep: Move and End MUST remain fenced (no stuck/phantom click).
            let held_touch_move = filter_raw(vec![
                touch_ev(1, TouchPhase::Move),
                ptr_ev(PointerButton::Primary, true),
            ]);
            assert!(held_touch_move.iter().all(|e| matches!(e, Event::PointerGone)));
            let held_touch_end = filter_raw(vec![
                touch_ev(1, TouchPhase::End),
                ptr_ev(PointerButton::Primary, false),
            ]);
            assert!(held_touch_end.iter().all(|e| matches!(e, Event::PointerGone)));

            // 5. Source switch to mouse/pointer: orphan pre-sleep/blocked release is dropped, fresh click admitted.
            let orphan_release = filter_raw(vec![ptr_ev(PointerButton::Secondary, false)]);
            assert!(orphan_release.iter().all(|e| matches!(e, Event::PointerGone)));
            let fresh_mouse_click = filter_raw(vec![
                ptr_ev(PointerButton::Secondary, true),
                ptr_ev(PointerButton::Secondary, false),
            ]);
            assert_eq!(fresh_mouse_click.len(), 2);

            // 6. Source switch to gamepad + native media key: pre-ready pad sample baselines only;
            //    first ready pad sample and fresh media key dispatch without duplicates.
            assert_eq!(pad_track.observe(pre_ready_pad, true), Some(false));
            let ready_pad = gate.capture(&input);
            assert_eq!(pad_track.observe(ready_pad, true), Some(true));
            assert_eq!(pad_track.observe(prev_wake, true), None);
            assert!(Input::queued_native_edge_current(&ctx, Some(ready_pad)));
            assert!(!Input::queued_native_edge_current(&ctx, Some(pre_ready_pad)));
        }
    }

    #[test]
    fn w53_m48b_sleep_disconnect_cannot_reestablish_a_retired_release_or_repeat() {
        use egui::{Event, Key, Modifiers};

        let ctx = egui::Context::default();
        let (input, publish) = Input::test_pair();
        ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, input.clone()));
        Input::install_output_gate(&ctx);
        let gate = Input::output_gate(&ctx).unwrap();
        let mut reader = Input::sample_track();
        let awake = gate.capture(&input);
        assert_eq!(reader.observe(awake, true), Some(true));

        publish(Action::PrepareForSleep);
        let asleep = input.stamp();
        assert!(reader.transition(asleep));
        let disconnected = gate.capture(&input);
        assert_eq!(reader.observe(disconnected, false), Some(false),
            "the real sleep-time disconnect only establishes inventory");

        publish(Action::Resume);
        let wake = input.stamp();
        assert!(reader.transition(wake));
        Input::output_cleanup(&ctx, wake);
        let returning_held = gate.capture(&input);
        Input::output_witness(&ctx, awake, true, false);
        assert!(!gate.permits(wake), "an old display receipt cannot unblock input");
        Input::output_witness(&ctx, wake, true, false);
        assert!(gate.permits(wake));

        // The held reconnect frame was captured before Ready even though the
        // reader gets it after Ready. Only the existing per-pad release fence
        // may use that baseline; it cannot dispatch a press or start a repeat.
        assert_eq!(reader.observe(returning_held, true), Some(false));
        let first_ready = gate.capture(&input);
        assert_eq!(reader.observe(first_ready, true), Some(true));
        assert_eq!(reader.observe(disconnected, true), None,
            "a delayed sleep inventory with no button cannot release the returning pad");
        assert_eq!(reader.observe(awake, true), None);
        assert_eq!(input.if_current(awake, || panic!("old repeat queued after Ready")), None::<()>);
        assert_eq!(input.if_current(returning_held, || panic!("baseline queued as a press")), None::<()>);

        // A fresh keyboard edge in the first Ready viewport frame is not
        // dependent on the disconnected pad's release. The old repeat still
        // cannot escape through the actual raw-input filter.
        let key = |key, repeat| Event::Key {
            key, physical_key: Some(key), pressed: true, repeat, modifiers: Modifiers::NONE,
        };
        let fresh = key(Key::Escape, false);
        let mut raw = egui::RawInput {
            events: vec![key(Key::ArrowDown, true), fresh.clone()], ..Default::default()
        };
        Input::filter_wake_touches(&ctx, &mut raw, Input::output_blocked(&ctx));
        assert_eq!(raw.events, vec![fresh]);

        // Only a newly captured current raw frame can carry a physical
        // release; fresh input may follow it in the same wake generation.
        let released = gate.capture(&input);
        assert_eq!(reader.observe(released, true), Some(true));
        assert_eq!(input.if_current(gate.capture(&input), || ()), Some(()));
    }

    #[test]
    fn w52_m28o_clock_settle_and_monitor_gap_multi_cycle_pad_sample_continuity() {
        let at = std::time::Instant::now();
        let mut stamp = InputStamp::default();
        let mut output = WakeOutputState::default();
        let mut reader = WakeSampleTrack::default();
        assert_eq!(reader.observe(stamp, true), Some(true));

        for _ in 0..4 {
            // Clock-only wake settling blocks input immediately, keeps continuity to settled Resume.
            let before_clock = stamp;
            assert!(stamp.begin_clock_settle());
            let settling = stamp;
            assert!(reader.transition(settling));
            assert_eq!(reader.observe(settling, true), Some(false));
            stamp.invalidate(Action::Resume);
            let wake = stamp;
            assert!(reader.transition(wake));
            output.clean(wake, at);
            assert!(!output.permits(wake, at));
            output.witness(wake, true, false);
            assert!(output.permits(wake, at));
            // Delayed settling sample baselines only; first fresh wake sample dispatches; stale pre-clock discarded.
            assert_eq!(reader.observe(settling, true), Some(false));
            assert_eq!(reader.observe(wake, true), Some(true));
            assert_eq!(reader.observe(before_clock, true), None);

            // Observation gap (MonitorLost -> Reconnected) retires old continuity and rejects stale frames.
            stamp.invalidate(Action::MonitorLost);
            let lost = stamp;
            assert!(reader.transition(lost));
            assert!(output.permits(lost, at));
            assert_eq!(reader.observe(lost, true), Some(true));
            stamp.invalidate(Action::Reconnected);
            let reconnected = stamp;
            assert!(!reader.transition(reconnected), "Reconnected must break continuity across observation gap");
            output.clean(reconnected, at);
            assert!(!output.permits(reconnected, at));
            output.witness(reconnected, true, false);
            assert!(output.permits(reconnected, at));
            assert_eq!(reader.observe(wake, true), None);
            assert_eq!(reader.observe(lost, true), None);
            let mut pre_ready = reconnected;
            pre_ready.sampled_before_output = true;
            assert_eq!(reader.observe(pre_ready, true), Some(false));
            assert_eq!(reader.observe(reconnected, true), Some(true));
        }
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

#[cfg(test)]
#[test]
fn w53_m46d_first_ready_frame_keeps_independent_fresh_mouse_click() {
    use egui::{Event, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    use super::state::State;

    let ctx = egui::Context::default();
    let (tx, rx) = watch::channel(InputStamp::default());
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, Input(rx)));
    Input::install_output_gate(&ctx);
    let mut state = State::default();
    assert_eq!(state.snapshot(false), None);

    let card_pos = egui::pos2(140.0, 100.0);
    let card = egui::Rect::from_center_size(card_pos, egui::vec2(80.0, 60.0));
    let touch = |phase| Event::Touch {
        device_id: TouchDeviceId(7),
        id: TouchId(1),
        phase,
        pos: egui::pos2(24.0, 48.0),
        force: None,
    };
    let button = |button, pressed| Event::PointerButton {
        button, pressed, pos: card_pos, modifiers: Modifiers::NONE,
    };
    let primary = |pressed| button(PointerButton::Primary, pressed);
    let secondary = |pressed| button(PointerButton::Secondary, pressed);
    let key = |key, repeat| Event::Key {
        key, physical_key: Some(key), pressed: true, repeat, modifiers: Modifiers::NONE,
    };
    let mut click_count = 0;
    let mut frame = |events| {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 240.0))),
            events, ..Default::default()
        };
        Input::filter_wake_touches(&ctx, &mut raw, Input::output_blocked(&ctx));
        let filtered = raw.events.clone();
        let mut clicks = (false, false);
        let mut output = ctx.run_ui(raw, |ui| {
            let response = ui.interact(card, egui::Id::new("m46d-wake-card"), egui::Sense::click());
            clicks = (response.clicked(), response.secondary_clicked());
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        click_count += usize::from(clicks.1);
        (filtered, clicks)
    };

    assert_eq!(frame(vec![touch(TouchPhase::Start), key(Key::ArrowDown, false)]).1, (false, false));
    let awake = Input::current_stamp(&ctx).unwrap();
    tx.send_modify(|stamp| stamp.invalidate(state.signal(true).unwrap()));
    assert_eq!(state.signal(true), None);
    assert_eq!(frame(vec![]).1, (false, false));
    tx.send_modify(|stamp| stamp.invalidate(state.signal(false).unwrap()));
    assert!(state.is_awake());
    assert_eq!(state.signal(false), None);
    let wake = Input::current_stamp(&ctx).unwrap();
    Input::output_cleanup(&ctx, wake);
    Input::output_witness(&ctx, awake, true, false);
    assert!(Input::output_blocked(&ctx), "old Ready cannot open a new wake");
    let (blocked, clicks) = frame(vec![secondary(true), key(Key::ArrowDown, true)]);
    assert!(blocked.iter().all(|event| matches!(event, Event::PointerGone)));
    assert_eq!(clicks, (false, false));

    // The first raw frame after this matching Ready also drains a late touch
    // end. Its projected primary edges are ambiguous, but a new secondary
    // press is independent. The old secondary up is not a fresh press.
    Input::output_witness(&ctx, wake, true, false);
    Input::output_cleanup(&ctx, wake);
    Input::output_witness(&ctx, wake, true, false);
    assert!(!Input::output_blocked(&ctx));
    let (first, clicks) = frame(vec![
        touch(TouchPhase::End), primary(false), Event::PointerGone,
        secondary(false), key(Key::ArrowDown, true), key(Key::Escape, false),
        secondary(true), secondary(false),
    ]);
    assert!(!first.iter().any(|event| matches!(event,
        Event::Touch { .. }
        | Event::PointerButton { button: PointerButton::Primary, .. }
        | Event::Key { key: Key::ArrowDown, .. }
    )));
    assert!(first.contains(&key(Key::Escape, false)), "first fresh keyboard edge survives");
    let fresh_mouse: Vec<_> = first.into_iter().filter(|event| matches!(event,
        Event::PointerButton { button: PointerButton::Secondary, .. }
    )).collect();
    assert_eq!(fresh_mouse, vec![secondary(true), secondary(false)], "first Ready must keep just the fresh click");
    assert_eq!(clicks, (false, true), "the actual card must see the click once");
    let (late, clicks) = frame(vec![secondary(false), primary(false)]);
    assert!(!late.iter().any(|event| matches!(event, Event::PointerButton { .. })));
    assert_eq!(clicks, (false, false));
    assert_eq!(click_count, 1);
}
