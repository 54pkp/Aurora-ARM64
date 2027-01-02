//! Live capture-only duplex controls. No device opening, persisted preference,
//! PCM, new audio route, or permission mutation.
use super::*;
use model::voice::{VoiceDuplexReadback, VoiceDuplexScope};
use voice::engine::{DuplexConfig, DuplexReadback};

const POLL: Duration = Duration::from_millis(50);
// Settings request, native route serial/instance, and exact engine activation.
type OutputOrigin = (Option<u64>, u64, u64, u64);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin {
    input: InputCaptureProof,
    output: Option<OutputOrigin>,
}

enum Sample {
    Unchanged,
    Observed(Option<OutputOrigin>, DuplexReadback),
}

enum Acceptance {
    Unchanged,
    Observed(VoiceDuplexReadback),
    Expired(tokio::time::Instant),
}

impl Acceptance {
    fn output_current(self, sampled: Option<OutputOrigin>,
        current: impl FnOnce() -> Option<OutputOrigin>,
        arrival: impl FnOnce() -> (tokio::time::Instant, std::time::Instant, std::time::SystemTime),
    ) -> Option<Self> {
        // Output transitions use their own native lock. The capture permit
        // closes the input side, but does not pin the speaker activation.
        if matches!(self, Self::Expired(_)) {
            return Some(self);
        }
        if current() != sampled {
            return None;
        }
        // The final output witness takes a separate lock after the capture
        // gate. Its wait can invalidate a sample accepted inside that gate,
        // even when the exact output activation was preserved.
        if let Self::Observed(read) = self {
            let (retry_from, now, wall) = arrival();
            if !read.fresh_at(now, wall) {
                return Some(Self::Expired(retry_from));
            }
        }
        Some(self)
    }
}

#[derive(Default)]
pub(super) struct Tracker {
    origin: Option<Origin>,
    scope: Option<VoiceDuplexScope>,
    serial: u64,
    due: Option<tokio::time::Instant>,
}

impl Tracker {
    pub(super) fn due(&self) -> Option<tokio::time::Instant> { self.due }
    fn should_observe(&self, now: tokio::time::Instant, force: bool) -> bool {
        force || self.due().is_none_or(|due| now >= due)
    }
    fn sample(
        &self,
        now: tokio::time::Instant,
        force: bool,
        input: &InputCaptureProof,
        output: impl Fn() -> Option<OutputOrigin>,
        read: impl FnOnce() -> Option<DuplexReadback>,
    ) -> Option<Sample> {
        let before = output();
        // An output wake can skip intermediate routes: A -> B -> A looks
        // unchanged by name (and even by native route identity). Poll DSP
        // on the existing cadence only while the exact activation is stable.
        if !self.should_observe(now, force)
            && self.origin.as_ref().is_none_or(|origin| {
                &origin.input == input && origin.output == before
            })
        {
            return Some(Sample::Unchanged);
        }
        let read = read()?;
        (output() == before).then_some(Sample::Observed(before, read))
    }

    pub(super) fn retire(&mut self) {
        self.origin = None;
        self.scope = None;
        self.due = None;
    }

    fn observe(&mut self, call: VoiceCallScope, origin: Origin, now: tokio::time::Instant) -> Option<VoiceDuplexScope> {
        self.due = Some(now + POLL);
        if self.origin.as_ref() != Some(&origin) || self.scope.is_none_or(|s| s.call != call) {
            self.scope = None;
            self.origin = None;
            self.serial = self.serial.checked_add(1)?;
            self.scope = Some(VoiceDuplexScope {
                call, capture: origin.input.context.capture_revision, stream: self.serial,
            });
            self.origin = Some(origin);
        }
        self.scope
    }

    fn observe_readback(&mut self, call: VoiceCallScope, origin: Origin, read: DuplexReadback,
        now: tokio::time::Instant, sampled_at: std::time::Instant,
        sampled_wall: std::time::SystemTime, accepted_at: std::time::Instant,
        accepted_wall: std::time::SystemTime) -> Option<VoiceDuplexReadback> {
        let output = origin.output;
        let output_changed = self.origin.as_ref().is_some_and(|previous| previous.output != output);
        let scope = self.observe(call, origin, now)?;
        let mut observed = project(scope, read, output, sampled_at, sampled_wall);
        // Do not carry the former output's applied bit across a stream edge.
        // The next exact engine sample can confirm a newly presented reference.
        if output_changed { observed.echo_applied = false; }
        // A scheduler stall, blocked engine gate, or suspend after sampling
        // cannot give an expired PCM-derived receipt a new timestamp. Retire
        // the old stream's publication authority before another observation.
        if !observed.fresh_at(accepted_at, accepted_wall) {
            self.retire();
            return None;
        }
        Some(observed)
    }
}

fn output_origin(engine: &Engine) -> Option<OutputOrigin> {
    engine.with_active_output_generation(|generation, request, route| {
        (!route.id.is_empty() && route.serial != 0 && route.instance != 0)
            .then_some((request, route.serial, route.instance, generation))
    }).flatten()
}

fn selection(change: &VoiceSettingsChange) -> Option<(VoiceDuplexScope, bool, bool)> {
    match change {
        VoiceSettingsChange::NoiseSuppression { enabled, scope } => Some((*scope, false, *enabled)),
        VoiceSettingsChange::EchoCancellation { enabled, scope } => Some((*scope, true, *enabled)),
        _ => None,
    }
}

fn next_selection(before: DuplexConfig, echo: bool, enabled: bool) -> Option<DuplexConfig> {
    let mut next = before;
    if echo { next.echo_cancellation = enabled; } else { next.noise_suppression = enabled; }
    (next != before).then_some(next)
}

fn configured(expected: DuplexConfig, actual: Option<DuplexReadback>) -> bool {
    actual.is_some_and(|read| read.selected == expected)
}

fn project(scope: VoiceDuplexScope, read: DuplexReadback, output: Option<OutputOrigin>,
    now: std::time::Instant, wall: std::time::SystemTime) -> VoiceDuplexReadback {
    VoiceDuplexReadback {
        scope, noise_selected: read.selected.noise_suppression,
        echo_selected: read.selected.echo_cancellation,
        // The engine only reports applied on a fresh actual captured frame;
        // a selected AEC with no presented reference stays waiting.
        noise_applied: read.selected.noise_suppression && read.noise_applied,
        echo_applied: output.is_some() && read.selected.echo_cancellation && read.echo_applied,
        sampled_at: now, sampled_wall: wall,
    }
}

impl Runner {
    // Same room lease -> synchronous capture registry order as existing
    // with_live_input_capture. The engine methods themselves take the gate and
    // key permit; never call them from within with_current_input_capture,
    // whose callback is already inside those locks.
    fn with_duplex_engine<R>(&self, machine: &Machine, call: VoiceCallScope,
        proof: &InputCaptureProof, use_engine: impl FnOnce(&Engine) -> R) -> Option<R> {
        if !self.input_capture_origin_current(machine, call, proof)
            || !self.conn.as_ref().is_some_and(|conn| voice_transport_live(conn, call.session))
        { return None; }
        let apply = || {
            let slot = self.capture.current.lock().unwrap();
            let (live, engine) = self.engine.as_ref()?;
            if *live != call || self.engine_setup != proof.context.setup
                || self.epoch.load(Ordering::Acquire) != call.session.epoch
                || self.capture.ticket() != proof.context.capture_revision
                || !slot.as_ref().is_some_and(|(registered, weak)|
                    *registered == call && weak.ptr_eq(&Arc::downgrade(engine)))
                || !self.conn.as_ref().is_some_and(|conn| voice_transport_live(conn, call.session))
            { return None; }
            Some(use_engine(engine))
        };
        if let CallTarget::Room { group, room } = call.target {
            let mut result = None;
            if self.room_lease.is_some_and(|(g,r,lease)| g == group && r == room
                && self.groups.as_ref().is_some_and(|registry|
                    registry.with_voice_lease(g, r, lease, || { result = apply(); })))
            { result } else { None }
        } else { apply() }
    }

    pub(super) fn retire_duplex(&mut self, machine: &mut Machine) -> bool {
        self.duplex.retire();
        let rb = &mut machine.settings.readback;
        let mut changed = rb.duplex.take().is_some() || rb.duplex_stream != self.duplex.serial;
        rb.duplex_stream = self.duplex.serial;
        if let Some(receipt) = rb.receipt.as_mut()
            && selection(&receipt.change).is_some()
            && receipt.outcome == VoiceSettingsOutcome::SelectedForCapture
        {
            receipt.outcome = VoiceSettingsOutcome::Stale;
            changed = true;
        }
        changed
    }

    pub(super) fn refresh_duplex(&mut self, machine: &mut Machine, force: bool) -> bool {
        let Some(proof) = self.capture_proof.clone() else { return self.retire_duplex(machine); };
        let Some(call) = machine.call_scope() else { return self.retire_duplex(machine); };
        let now = tokio::time::Instant::now();
        // With no published origin, preserve the bounded retry after a failed sample.
        if self.duplex.origin.is_none() && !self.duplex.should_observe(now, force) { return false; }
        // Conservative lower bound: record both clocks BEFORE any lock or
        // engine sample; a delayed acceptance may not renew old evidence.
        let sampled_at = std::time::Instant::now();
        let sampled_wall = std::time::SystemTime::now();
        // The engine and PTT key can retire a proof between sampling and
        // acceptance, even before their actor event arrives. Close the
        // observation (including the cached fast path) under that exact
        // permit. The callback only changes a private in-memory projection.
        let mut tracker = std::mem::take(&mut self.duplex);
        let acceptance = self.with_duplex_engine(machine, call, &proof, |engine| {
            let sample = tracker.sample(now, force, &proof, || output_origin(engine),
                || engine.duplex_readback(&proof))?;
            let sampled_output = match &sample {
                Sample::Unchanged => tracker.origin.as_ref()?.output,
                Sample::Observed(output, _) => *output,
            };
            let accepted = engine.with_current_input_capture(&proof, || match sample {
                Sample::Unchanged => Acceptance::Unchanged,
                Sample::Observed(output, read) => {
                    let accepted = tokio::time::Instant::now();
                    match tracker.observe_readback(call, Origin { input: proof.clone(), output }, read,
                        accepted, sampled_at, sampled_wall, std::time::Instant::now(), std::time::SystemTime::now())
                    {
                        Some(observed) => Acceptance::Observed(observed),
                        None => Acceptance::Expired(accepted),
                    }
                }
            })?;
            // Do not call Engine inside with_current_input_capture: the gate
            // and key permit are already held. Check the exact output again
            // after their release; a replacement in the handoff retires the
            // tentative observation (including the cached fast path).
            accepted.output_current(sampled_output, || output_origin(engine), ||
                (tokio::time::Instant::now(), std::time::Instant::now(), std::time::SystemTime::now()))
        }).flatten();
        self.duplex = tracker;
        let observed = match acceptance {
            Some(Acceptance::Unchanged) => return false,
            Some(Acceptance::Observed(observed)) => observed,
            invalid => {
                let changed = self.retire_duplex(machine);
                // Preserve the existing bounded in-memory retry, not an edit.
                let retry_from = match invalid {
                    Some(Acceptance::Expired(accepted)) => accepted,
                    _ => now,
                };
                self.duplex.due = Some(retry_from + POLL);
                return changed;
            }
        };
        let scope = observed.scope;
        let rb = &mut machine.settings.readback;
        let changed = rb.duplex != Some(observed) || rb.duplex_stream != scope.stream;
        rb.duplex_stream = scope.stream;
        rb.duplex = Some(observed);
        if let Some(receipt) = rb.receipt.as_mut()
            && selection(&receipt.change).is_some_and(|(old,_,_)| old != scope)
            && receipt.outcome == VoiceSettingsOutcome::SelectedForCapture
        {
            receipt.outcome = VoiceSettingsOutcome::Stale;
            return true;
        }
        changed
    }

    pub(super) fn edit_duplex(&mut self, machine: &mut Machine, ticket: VoiceSettingsTicket,
        change: VoiceSettingsChange) {
        let Some((scope, echo, enabled)) = selection(&change) else { return; };
        // A fresh observation is required even if the old UI generation looked
        // valid. Never re-target the user's old intention onto a new stream.
        self.refresh_duplex(machine, true);
        let Some(observed) = machine.settings.readback.duplex.filter(|r|
            r.scope == scope && ticket.call == Some(scope.call) && ticket.session == scope.call.session)
        else {
            self.settings_receipt(machine, ticket, change, VoiceSettingsOutcome::Stale);
            return;
        };
        let Some(origin) = self.duplex.origin.clone() else {
            self.settings_receipt(machine, ticket, change, VoiceSettingsOutcome::Stale);
            return;
        };
        let actual = self.with_duplex_engine(machine, scope.call, &origin.input, |engine| {
            if !observed.fresh_at(std::time::Instant::now(), std::time::SystemTime::now())
                || output_origin(engine) != origin.output
            { return Err(VoiceSettingsOutcome::Stale); }
            let Some(before) = engine.duplex_readback(&origin.input) else {
                return Err(VoiceSettingsOutcome::Stale);
            };
            if before.selected.noise_suppression != observed.noise_selected
                || before.selected.echo_cancellation != observed.echo_selected
            { return Err(VoiceSettingsOutcome::Stale); }
            let Some(expected) = next_selection(before.selected, echo, enabled) else {
                return Err(VoiceSettingsOutcome::Stale);
            };
            if !observed.fresh_at(std::time::Instant::now(), std::time::SystemTime::now()) {
                return Err(VoiceSettingsOutcome::Stale);
            }
            match engine.set_duplex_processing_scoped(&origin.input,
                origin.output.map(|(_, _, _, generation)| generation), expected) {
                None => return Err(VoiceSettingsOutcome::Stale),
                Some(false) => return Err(VoiceSettingsOutcome::Unavailable),
                Some(true) => {}
            }
            // No effect/persistence claim from a setter boolean alone.
            if output_origin(engine) != origin.output
                || !configured(expected, engine.duplex_readback(&origin.input))
            { return Err(VoiceSettingsOutcome::Stale); }
            Ok(expected)
        });
        let outcome = match actual {
            Some(Ok(expected)) => {
                self.refresh_duplex(machine, true);
                if machine.settings.readback.duplex.is_some_and(|r| r.scope == scope
                    && r.noise_selected == expected.noise_suppression
                    && r.echo_selected == expected.echo_cancellation)
                {
                    // No SaveSettings, no preference for a subsequent call.
                    machine.settings.readback.revision += 1;
                    self.edits.fields.insert(SettingsField::Duplex, machine.settings.readback.revision);
                    VoiceSettingsOutcome::SelectedForCapture
                } else { VoiceSettingsOutcome::Stale }
            }
            Some(Err(outcome)) => {
                self.refresh_duplex(machine, true);
                outcome
            }
            None => {
                self.retire_duplex(machine);
                VoiceSettingsOutcome::Stale
            }
        };
        self.settings_receipt(machine, ticket, change, outcome);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture_call() -> VoiceCallScope {
        VoiceCallScope { session: VoiceSessionScope { account: 1, epoch: 2 },
            generation: 3, target: CallTarget::Friend(4) }
    }
    fn fixture_origin(call: VoiceCallScope) -> Origin {
        Origin {
            input: InputCaptureProof {
                context: InputCaptureContext { call: Runner::pad_call(call), setup: 5,
                    settings_revision: 6, capture_revision: 7 },
                permission_generation: 8, key_epoch: 9,
                route: voice::audio::DeviceRoute { id: "fixture".into(), serial: 10, instance: 11 },
            },
            output: Some((None, 12, 13, 1)),
        }
    }

    #[test]
    fn w52_duplex_controls_actual_scope_retires_old_capture_output_and_login() {
        let call = fixture_call();
        let start = fixture_origin(call);
        let now = tokio::time::Instant::now();
        let mut tracker = Tracker::default();
        let first = tracker.observe(call, start.clone(), now).unwrap();
        assert_eq!(tracker.observe(call, start.clone(), now), Some(first));
        for changed in [
            Origin { input: InputCaptureProof { key_epoch: 10, ..start.input.clone() }, ..start.clone() },
            Origin { input: InputCaptureProof { permission_generation: 10, ..start.input.clone() }, ..start.clone() },
            Origin { input: InputCaptureProof { route: voice::audio::DeviceRoute {
                instance: 14, ..start.input.route.clone() }, ..start.input.clone() }, ..start.clone() },
            Origin { output: Some((None,12,14,2)), ..start.clone() },
            Origin { output: None, ..start.clone() },
        ] {
            let previous = tracker.scope.unwrap();
            let next = tracker.observe(call, changed, now).unwrap();
            assert_ne!(previous, next);
            assert_eq!(next.capture, first.capture);
        }
        tracker.retire();
        assert!(tracker.scope.is_none() && tracker.due().is_none());
        assert_ne!(tracker.observe(call, start, now), Some(first));
        let login = VoiceCallScope { session: VoiceSessionScope { epoch: 99, ..call.session }, ..call };
        assert_ne!(tracker.observe(login, fixture_origin(login), now), Some(first));
    }

    #[test]
    fn w53_duplex_output_change_forces_immediate_scope_rotation_before_poll_due() {
        let call = fixture_call();
        let origin = fixture_origin(call);
        let now = tokio::time::Instant::now();
        let sampled_at = std::time::Instant::now();
        let sampled_wall = std::time::SystemTime::now();
        let read = DuplexReadback { selected: DuplexConfig { noise_suppression: true, echo_cancellation: true },
            noise_applied: true, echo_applied: true };
        let mut tracker = Tracker::default();
        let first = tracker.observe_readback(call, origin.clone(), read, now, sampled_at, sampled_wall, sampled_at, sampled_wall).unwrap();
        assert!(first.noise_applied && first.echo_applied);
        let mut early = now + Duration::from_millis(1);
        assert_eq!(tracker.due(), Some(now + POLL));
        assert!(!tracker.should_observe(early, false) && tracker.should_observe(early, true));
        let mut previous = first.scope;
        // Explicit output request, same-name replacement, unplug, then a
        // different generation returning. Each uses the actual Tracker path.
        for output in [Some((None, 12, 13, 2)), Some((Some(55), 12, 14, 3)), Some((None, 12, 15, 4)), None, Some((None, 12, 16, 5))] {
            assert!(tracker.should_observe(early, true));
            let rotated = tracker.observe_readback(call, Origin { output, ..origin.clone() }, read, early,
                sampled_at, sampled_wall, sampled_at, sampled_wall).unwrap();
            assert_ne!(rotated.scope, previous);
            assert_eq!(rotated.scope.capture, first.scope.capture);
            assert!(rotated.noise_selected && rotated.noise_applied && rotated.echo_selected);
            assert!(!rotated.echo_applied, "never retain the old output's AEC on the first publication");
            assert!(!tracker.should_observe(early, false));
            let fresh = tracker.observe_readback(call, Origin { output, ..origin.clone() }, read,
                early + POLL, sampled_at, sampled_wall, sampled_at, sampled_wall).unwrap();
            assert_eq!(fresh.scope, rotated.scope);
            assert_eq!(fresh.echo_applied, output.is_some());
            previous = fresh.scope;
            early += POLL + Duration::from_millis(1);
        }
    }

    #[test]
    fn m43t_duplex_picker_coalesced_return_retires_echo_before_poll() {
        let call = fixture_call();
        let initial_a = fixture_origin(call);
        let now = tokio::time::Instant::now();
        let early = now + Duration::from_millis(1);
        let mono = std::time::Instant::now();
        let wall = std::time::SystemTime::now();
        let read = DuplexReadback {
            selected: DuplexConfig { noise_suppression: true, echo_cancellation: true },
            noise_applied: true,
            echo_applied: true,
        };
        let mut tracker = Tracker::default();
        let first = tracker.observe_readback(call, initial_a.clone(), read, now,
            mono, wall, mono, wall).unwrap();
        assert!(first.echo_applied);
        assert!(matches!(tracker.sample(early, false, &initial_a.input,
            || initial_a.output, || panic!("a pending B must not disturb the live A")),
            Some(Sample::Unchanged)));

        // Neither the B activation nor its retirement reached the actor
        // before A was selected again. The native A route is unchanged.
        let returned_a = Some((Some(43), 12, 13, 3));
        let Some(Sample::Observed(output, read)) =
            tracker.sample(early, false, &initial_a.input, || returned_a, || Some(read))
            else { panic!("the new activation must be sampled before the regular poll"); };
        assert_eq!(output, returned_a);
        let rotated = tracker.observe_readback(call, Origin { output, ..initial_a.clone() }, read,
            early, mono, wall, mono, wall).unwrap();
        assert_ne!(rotated.scope, first.scope);
        assert_eq!(rotated.scope.capture, first.scope.capture);
        assert!(rotated.noise_applied && rotated.echo_selected);
        assert!(!rotated.echo_applied, "the first publication must not carry A's previous echo receipt");

        // A same-name replacement can also keep the request and native serial.
        let replacement_a = Some((Some(43), 12, 14, 4));
        let output_at_gate = std::cell::Cell::new(returned_a);
        assert!(tracker.sample(early, true, &initial_a.input, || output_at_gate.get(), || {
            output_at_gate.set(replacement_a);
            Some(read)
        }).is_none(), "a read spanning two activations belongs to neither");
        // A later recovery can reuse both the request and the whole native
        // route; the engine activation generation is still new.
        let recovered_a = Some((Some(43), 12, 14, 5));
        let mut previous = rotated.scope;
        for wanted in [replacement_a, recovered_a] {
            let Some(Sample::Observed(output, read)) =
                tracker.sample(early, false, &initial_a.input, || wanted, || Some(read))
                else { panic!("same-name replacement or exact-route recovery must bypass the poll"); };
            assert_eq!(output, wanted);
            let changed = tracker.observe_readback(call, Origin { output, ..initial_a.clone() }, read,
                early, mono, wall, mono, wall).unwrap();
            assert_ne!(changed.scope, previous);
            assert!(changed.echo_selected && !changed.echo_applied);
            previous = changed.scope;
        }

        let due = early + POLL;
        let Some(Sample::Observed(output, read)) =
            tracker.sample(due, false, &initial_a.input, || recovered_a, || Some(read))
            else { panic!("regular poll must still observe the current output"); };
        assert_eq!(output, recovered_a);
        let fresh = tracker.observe_readback(call, Origin { output, ..initial_a }, read,
            due, mono, wall, mono, wall).unwrap();
        assert_eq!(fresh.scope, previous);
        assert!(fresh.echo_applied, "fresh evidence on the exact replacement may report applied");
    }

    #[test]
    fn m42m_duplex_delayed_back_readback_cannot_renew_old_receipt() {
        let call = fixture_call();
        let original = fixture_origin(call);
        let read = DuplexReadback {
            selected: DuplexConfig { noise_suppression: true, echo_cancellation: true },
            noise_applied: true, echo_applied: true,
        };
        let now = tokio::time::Instant::now();
        let mono = std::time::Instant::now();
        let wall = std::time::SystemTime::now();
        let mut tracker = Tracker::default();
        let first = tracker.observe_readback(call, original.clone(), read, now,
            mono, wall, mono, wall).unwrap();
        // A clock mismatch, long gate stall or an old response crossing
        // reconnect cannot renew an applied status by timestamping at arrival.
        let late = Duration::from_millis(121);
        assert!(tracker.observe_readback(call, original.clone(), read, now + late,
            mono, wall, mono + late, wall + late).is_none());
        assert!(tracker.scope.is_none());
        let new_call = VoiceCallScope { generation: call.generation + 1, ..call };
        assert!(tracker.observe_readback(new_call, fixture_origin(new_call), read, now + late,
            mono, wall, mono + Duration::from_millis(1), wall + late).is_none());
        assert!(tracker.scope.is_none());
        let new_time = mono + late;
        let new_wall = wall + late;
        let fresh = tracker.observe_readback(new_call, fixture_origin(new_call), read, now + late,
            new_time, new_wall, new_time, new_wall).unwrap();
        assert_ne!(fresh.scope, first.scope);
        assert_eq!(fresh.scope.call, new_call);
        assert_eq!(fresh.sampled_at, new_time);
        assert_eq!(fresh.sampled_wall, new_wall);
    }

    #[test]
    fn w52_duplex_controls_selection_and_real_signal_are_independent() {
        let off = DuplexConfig::default();
        let noise = next_selection(off, false, true).unwrap();
        let both = next_selection(noise, true, true).unwrap();
        assert!(both.noise_suppression && both.echo_cancellation);
        assert_eq!(next_selection(both, true, false), Some(noise));
        assert!(next_selection(noise, false, true).is_none());
        let read = DuplexReadback { selected: both, noise_applied: true, echo_applied: false };
        assert!(configured(both, Some(read)) && !configured(noise, Some(read)) && !configured(both, None));
        let scope = VoiceDuplexScope { call: fixture_call(), capture: 7, stream: 8 };
        let now = std::time::Instant::now();
        let wall = std::time::SystemTime::now();
        let output = Some((Some(1), 12, 13, 1));
        let observed = project(scope, read, output, now, wall);
        assert!(observed.echo_selected && !observed.echo_applied && observed.noise_applied);
        assert!(observed.fresh_at(now, wall));
        assert!(!observed.fresh_at(now + Duration::from_millis(121), wall + Duration::from_millis(121)));
        assert!(!observed.fresh_at(now, wall + Duration::from_secs(60)));
        let none = project(scope, DuplexReadback { selected: off, noise_applied: true, echo_applied: true }, output, now, wall);
        assert!(!none.noise_applied && !none.echo_applied);

        // Real output loss can lead the next DSP sample: preserve only the
        // independently verified capture processing, not stale echo activity.
        let sample = DuplexReadback { echo_applied: true, ..read };
        let lost = project(scope, sample, None, now, wall);
        assert!(lost.noise_applied && lost.echo_selected && !lost.echo_applied);
        let recovered = project(VoiceDuplexScope { stream: scope.stream + 1, ..scope }, sample,
            Some((Some(2), 12, 14, 2)), now, wall);
        assert!(recovered.echo_applied && recovered.scope != lost.scope);
    }

    #[test]
    fn m53l_duplex_acceptance_fences_output_handoff_after_capture_gate() {
        let call = fixture_call();
        let first = fixture_origin(call);
        let now = tokio::time::Instant::now();
        let mono = std::time::Instant::now();
        let wall = std::time::SystemTime::now();
        let read = DuplexReadback { selected: DuplexConfig {
            noise_suppression: true, echo_cancellation: true },
            noise_applied: true, echo_applied: true };
        let mut tracker = Tracker::default();
        let displayed = tracker.observe_readback(call, first.clone(), read, now,
            mono, wall, mono, wall).unwrap();
        assert!(displayed.echo_applied);
        let arrival = || (now, mono, wall);
        let same_name_new_pipe = Some((None, 12, 13, 2));
        // The engine read succeeded before the capture acceptance point.
        // Both a fresh receipt and a cached early frame must lose authority
        // if the speaker activation changed before that point.
        assert!(Acceptance::Observed(displayed)
            .output_current(first.output, || same_name_new_pipe, arrival).is_none());
        assert!(Acceptance::Unchanged
            .output_current(first.output, || same_name_new_pipe, arrival).is_none());
        assert!(Acceptance::Unchanged
            .output_current(first.output, || None, arrival).is_none());
        assert!(Acceptance::Unchanged
            .output_current(None, || same_name_new_pipe, arrival).is_none());
        assert!(matches!(Acceptance::Unchanged
            .output_current(first.output, || first.output, arrival), Some(Acceptance::Unchanged)));
        assert!(matches!(Acceptance::Observed(displayed)
            .output_current(first.output, || first.output, arrival), Some(Acceptance::Observed(r)) if r == displayed));
        assert!(matches!(Acceptance::Expired(now)
            .output_current(first.output, || panic!("expired evidence must not read output"),
                || panic!("already expired evidence must not read clocks")),
            Some(Acceptance::Expired(at)) if at == now));
    }

    #[test]
    fn m57c_duplex_output_handoff_cannot_publish_a_sample_that_expired_on_the_last_lock() {
        let call = fixture_call();
        let speaker = fixture_origin(call);
        let now = tokio::time::Instant::now();
        let mono = std::time::Instant::now();
        let wall = std::time::SystemTime::now();
        let read = DuplexReadback {
            selected: DuplexConfig { noise_suppression: true, echo_cancellation: true },
            noise_applied: true,
            echo_applied: true,
        };
        let mut tracker = Tracker::default();
        let earliest = Duration::from_millis(111);
        let deadline = Duration::from_millis(120);
        let observed = tracker.observe_readback(call, speaker.clone(), read, now + earliest,
            mono, wall, mono + earliest, wall + earliest).unwrap();
        assert!(observed.noise_applied && observed.echo_applied);
        let reached_output = std::cell::Cell::new(false);
        let exact_output_after_wait = || {
            reached_output.set(true);
            speaker.output
        };
        for (elapsed, wall_elapsed) in [
            (deadline, deadline),
            (Duration::from_millis(112), deadline),
            (deadline, Duration::from_millis(112)),
            (Duration::from_millis(112), Duration::from_millis(96)),
        ] {
            reached_output.set(false);
            assert!(matches!(Acceptance::Observed(observed).output_current(speaker.output,
                exact_output_after_wait, || {
                    // Premature sampling would still observe the gate's
                    // clocks, not the post-output-lock publication clocks.
                    let (elapsed, wall_elapsed) = if reached_output.get() {
                        (elapsed, wall_elapsed)
                    } else { (earliest, earliest) };
                    (now + elapsed, mono + elapsed, wall + wall_elapsed)
                }), Some(Acceptance::Expired(at)) if at == now + elapsed),
                "A gate-accepted sample must not survive the final output proof wait");
        }

        // Output loss, then reselect of the same device through a fresh
        // activation; old evidence still cannot claim the new target.
        let headset = Some((Some(18), 12, 13, 2));
        for next in [None, headset] {
            assert!(Acceptance::Observed(observed).output_current(speaker.output,
                || next, || panic!("a foreign activation is never a timing retry")).is_none());
        }
        tracker.retire();
        let recovered = now + deadline;
        let new_mono = mono + deadline;
        let new_wall = wall + deadline;
        let lost = tracker.observe_readback(call, Origin { output: None, ..speaker.clone() },
            read, recovered, new_mono, new_wall, new_mono, new_wall).unwrap();
        assert!(lost.noise_applied && !lost.echo_applied);
        assert_ne!(lost.scope.stream, observed.scope.stream);
        let newly_selected = tracker.observe_readback(call, Origin { output: headset, ..speaker.clone() },
            read, recovered, new_mono, new_wall, new_mono, new_wall).unwrap();
        assert!(newly_selected.noise_applied && !newly_selected.echo_applied);
        assert_eq!(newly_selected.scope.capture, observed.scope.capture);
        assert_ne!(newly_selected.scope.stream, lost.scope.stream);
        let later = recovered + POLL;
        let fresh = tracker.observe_readback(call, Origin { output: headset, ..speaker }, read, later,
            new_mono + POLL, new_wall + POLL, new_mono + POLL, new_wall + POLL).unwrap();
        assert!(matches!(Acceptance::Observed(fresh).output_current(headset, || headset,
            || (later, new_mono + POLL, new_wall + POLL)), Some(Acceptance::Observed(r))
            if r.scope == newly_selected.scope && r.noise_applied && r.echo_applied));
    }

}
