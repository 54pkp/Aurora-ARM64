//! Deterministic ordinary NativeSource activators. No hardware or global
//! state is touched here; the admitted host supplies one monotonic sample.
use std::time::{Duration, Instant};
use super::{NativeActivator, NativeCommand, NativeCommandProgram, NativeTarget,
    MAX_NATIVE_COMMANDS, MAX_NATIVE_SUBCOMMANDS};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Targets {
    pub buttons: u16,
    pub lt: bool,
    pub rt: bool,
}
impl Targets {
    pub fn add(&mut self, target: NativeTarget) {
        match target {
            NativeTarget::Lt => self.lt = true,
            NativeTarget::Rt => self.rt = true,
            _ => self.buttons |= target.mask(),
        }
    }
    pub fn has(self, target: NativeTarget) -> bool {
        match target {
            NativeTarget::Lt => self.lt,
            NativeTarget::Rt => self.rt,
            _ => self.buttons & target.mask() != 0,
        }
    }
    pub fn union(&mut self, other: Self) {
        self.buttons |= other.buttons;
        self.lt |= other.lt;
        self.rt |= other.rt;
    }
}

#[derive(Clone, Copy)]
struct DoubleClock {
    cmd_id: u32,
    window_ms: u16,
    target: NativeTarget,
    subcommands: [NativeTarget; MAX_NATIVE_SUBCOMMANDS],
    sub_len: u8,
    first_release: Option<Instant>,
    second: bool,
    await_release: bool,
}

impl Default for DoubleClock {
    fn default() -> Self {
        Self {
            cmd_id: 0,
            window_ms: 0,
            target: NativeTarget::Unbound,
            subcommands: [NativeTarget::Unbound; MAX_NATIVE_SUBCOMMANDS],
            sub_len: 0,
            first_release: None,
            second: false,
            await_release: false,
        }
    }
}

impl DoubleClock {
    fn matches(&self, cmd: &NativeCommand, window_ms: u16) -> bool {
        self.cmd_id == cmd.id
            && self.window_ms == window_ms
            && self.target == cmd.target
            && usize::from(self.sub_len) == cmd.subcommands.len()
            && self.subcommands[..cmd.subcommands.len()] == cmd.subcommands[..]
    }

    fn for_command(cmd: &NativeCommand, window_ms: u16, await_release: bool) -> Self {
        let mut subcommands = [NativeTarget::Unbound; MAX_NATIVE_SUBCOMMANDS];
        for (slot, &target) in subcommands.iter_mut().zip(&cmd.subcommands) {
            *slot = target;
        }
        Self {
            cmd_id: cmd.id,
            window_ms,
            target: cmd.target,
            subcommands,
            sub_len: cmd.subcommands.len() as u8,
            first_release: None,
            second: false,
            await_release,
        }
    }
}

/// A source has its own physical press instant. Double Press has independent
/// per-main-command pairing windows keyed by stable command identity and
/// parameters (never slice index); long/repeat derive absolute elapsed time,
/// never frame count, enqueue/catch-up or the previous frame's budget.
#[derive(Clone, Copy, Default)]
pub(super) struct SourceClock {
    pressed: Option<Instant>,
    double: [DoubleClock; MAX_NATIVE_COMMANDS],
}

fn age(now: Instant, then: Instant) -> Option<Duration> { now.checked_duration_since(then) }

impl SourceClock {
    pub fn sample(&mut self, program: &NativeCommandProgram, down: bool, now: Instant) -> Targets {
        let mut out = Targets::default();
        // The configuration is already bounded by the verified route.
        // Fail closed if a caller ever supplies an invalid program.
        if !program.valid() { *self = Self::default(); return out; }
        if self.pressed.is_some_and(|at| age(now, at).is_none()) {
            *self = Self::default();
            return out;
        }
        let rising = down && self.pressed.is_none();
        let falling = !down && self.pressed.is_some();
        if rising { self.pressed = Some(now); }
        let elapsed = self.pressed.and_then(|at| age(now, at)).unwrap_or_default();
        let previous = self.double;
        let mut next = [DoubleClock::default(); MAX_NATIVE_COMMANDS];
        for (slot, cmd) in program.commands.iter().enumerate() {
            let active = match cmd.activator {
                NativeActivator::Press => down,
                NativeActivator::LongPress { hold_ms } => down && elapsed >= Duration::from_millis(u64::from(hold_ms)),
                NativeActivator::DoublePress { window_ms } => {
                    let window = Duration::from_millis(u64::from(window_ms));
                    let mut clock = previous.iter().copied()
                        .find(|entry| entry.matches(cmd, window_ms))
                        .unwrap_or_else(|| DoubleClock::for_command(cmd, window_ms, self.pressed.is_some() && !rising));
                    if rising {
                        clock.second = clock.first_release.take().and_then(|at| age(now, at))
                            .is_some_and(|gap| gap <= window);
                    }
                    if falling {
                        // Nonoverlapping pairs: the second release cannot
                        // seed a third press. A long first hold is not a click,
                        // and a hold that began before this command cannot arm it.
                        clock.first_release = (!clock.second && !clock.await_release && elapsed <= window).then_some(now);
                        clock.second = false;
                        clock.await_release = false;
                    } else if !down && clock.first_release.is_some_and(|at| age(now, at).is_none_or(|gap| gap > window)) {
                        clock.first_release = None;
                    }
                    next[slot] = clock;
                    down && clock.second
                }
                NativeActivator::HoldRepeat { period_ms } => {
                    let period = u128::from(period_ms);
                    // At most one current pulse. Missed ticks are not replayed.
                    down && elapsed.as_millis() % period < period / 2
                }
            };
            if active { for target in cmd.targets() { out.add(target); } }
        }
        self.double = next;
        if falling { self.pressed = None; }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn program(activator: NativeActivator) -> NativeCommandProgram {
        NativeCommandProgram { commands: vec![NativeCommand { id: 1, target: NativeTarget::A,
            activator, subcommands: vec![NativeTarget::Lt] }] }
    }

    #[test]
    fn w52_native_command_activators_use_explicit_time_and_nonoverlapping_double_pairs() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let long = program(NativeActivator::LongPress { hold_ms: 300 });
        let mut source = SourceClock::default();
        assert_eq!(source.sample(&long, true, at(0)), Targets::default());
        assert_eq!(source.sample(&long, true, at(299)), Targets::default());
        assert!(source.sample(&long, true, at(300)).has(NativeTarget::A));
        assert_eq!(source.sample(&long, false, at(301)), Targets::default());
        assert_eq!(source.sample(&long, true, at(500)), Targets::default());
        assert_eq!(source.sample(&long, false, at(550)), Targets::default());

        let double = program(NativeActivator::DoublePress { window_ms: 300 });
        let mut source = SourceClock::default();
        assert_eq!(source.sample(&double, true, at(0)), Targets::default());
        assert_eq!(source.sample(&double, false, at(20)), Targets::default());
        assert!(source.sample(&double, true, at(320)).has(NativeTarget::Lt));
        assert_eq!(source.sample(&double, false, at(330)), Targets::default());
        assert_eq!(source.sample(&double, true, at(340)), Targets::default());
        source.sample(&double, false, at(350));
        assert_eq!(source.sample(&double, true, at(651)), Targets::default());

        let turbo = program(NativeActivator::HoldRepeat { period_ms: 100 });
        let mut source = SourceClock::default();
        assert!(source.sample(&turbo, true, at(0)).has(NativeTarget::A));
        assert!(source.sample(&turbo, true, at(49)).has(NativeTarget::Lt));
        assert_eq!(source.sample(&turbo, true, at(50)), Targets::default());
        assert!(source.sample(&turbo, true, at(100)).has(NativeTarget::A));
        assert_eq!(source.sample(&turbo, true, at(275)), Targets::default());
        assert_eq!(source.sample(&turbo, false, at(276)), Targets::default());
        assert!(source.sample(&turbo, true, at(280)).has(NativeTarget::A));
    }

    #[test]
    fn m29r_double_clock_binds_stable_command_id_and_resets_on_param_change() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cmd = |id, target, activator, subcommands| NativeCommand { id, target, activator, subcommands };

        // 1. Reorder [id=1, id=2] -> [id=2, id=1] within <=250ms:
        //    First tap lasts 150ms: arms id=1 (window 300ms) but NOT id=2 (window 100ms).
        let c1 = cmd(1, NativeTarget::A, NativeActivator::DoublePress { window_ms: 300 }, vec![]);
        let c2 = cmd(2, NativeTarget::B, NativeActivator::DoublePress { window_ms: 100 }, vec![]);
        let order_12 = NativeCommandProgram { commands: vec![c1.clone(), c2.clone()] };
        let order_21 = NativeCommandProgram { commands: vec![c2.clone(), c1.clone()] };
        let mut source = SourceClock::default();
        assert_eq!(source.sample(&order_12, true, at(0)), Targets::default());
        assert_eq!(source.sample(&order_12, false, at(150)), Targets::default());
        // Swap order before second tap (50ms gap <= 100ms and <= 250ms):
        // id=2 must NOT inherit id=1's first_release, while id=1 still fires A.
        let second = source.sample(&order_21, true, at(200));
        assert!(second.has(NativeTarget::A));
        assert!(!second.has(NativeTarget::B));
        // Swapping back while still held must keep A on id=1 and never leak second=true to id=2.
        let held_swap = source.sample(&order_12, true, at(220));
        assert!(held_swap.has(NativeTarget::A));
        assert!(!held_swap.has(NativeTarget::B));
        assert_eq!(source.sample(&order_12, false, at(230)), Targets::default());

        // 2. Modifying DoublePress window_ms on the same cmd.id invalidates the prior pairing window.
        let wide = NativeCommandProgram {
            commands: vec![cmd(1, NativeTarget::A, NativeActivator::DoublePress { window_ms: 500 }, vec![])],
        };
        let narrow = NativeCommandProgram {
            commands: vec![cmd(1, NativeTarget::A, NativeActivator::DoublePress { window_ms: 100 }, vec![])],
        };
        let mut source = SourceClock::default();
        assert_eq!(source.sample(&wide, true, at(0)), Targets::default());
        assert_eq!(source.sample(&wide, false, at(200)), Targets::default());
        // 50ms later under narrow window: must NOT false-trigger, starts fresh tap 1.
        assert_eq!(source.sample(&narrow, true, at(250)), Targets::default());
        // Release after 30ms (<= 100ms) and press 60ms later (<= 100ms): triggers cleanly under narrow window.
        assert_eq!(source.sample(&narrow, false, at(280)), Targets::default());
        assert!(source.sample(&narrow, true, at(340)).has(NativeTarget::A));
        // Editing window_ms while still held stops output and releasing that prior hold cannot seed tap 1.
        assert_eq!(source.sample(&wide, true, at(360)), Targets::default());
        assert_eq!(source.sample(&wide, false, at(380)), Targets::default());
        assert_eq!(source.sample(&wide, true, at(420)), Targets::default());
        assert_eq!(source.sample(&wide, false, at(440)), Targets::default());
        assert!(source.sample(&wide, true, at(500)).has(NativeTarget::A));
    }

    #[test]
    fn w53_m48o_native_chord_releases_across_scope_and_reversed_frames() {
        use super::super::{NativeCommandBank, NativeSource, NativeSourceGate};
        use crate::vpad::VirtualPadState;

        let source = NativeSource::LtSoft;
        let physical = source.bit();
        let entries = std::collections::BTreeMap::new();
        let commands = NativeCommandBank::from([(
            source,
            NativeCommandProgram {
                commands: vec![
                    NativeCommand {
                        id: 1,
                        target: NativeTarget::A,
                        activator: NativeActivator::LongPress { hold_ms: 250 },
                        subcommands: vec![NativeTarget::Lt],
                    },
                    NativeCommand {
                        id: 2,
                        target: NativeTarget::B,
                        activator: NativeActivator::DoublePress { window_ms: 200 },
                        subcommands: vec![NativeTarget::Rt],
                    },
                ],
            },
        )]);
        let scope_a = serde_json::json!({"fixture_action_set": "first"});
        let scope_b = serde_json::json!({"fixture_action_set": "second"});
        let route_a = Some(((1, 2, 3, 4), Some(7), Some((&scope_a, None)), &entries, &commands));
        let route_b = Some(((1, 2, 3, 4), Some(7), Some((&scope_b, None)), &entries, &commands));
        let mut gate = NativeSourceGate::default();
        let start = Instant::now();
        let mut edges = Vec::new();
        let mut frame = |ms, second_scope, down, expected: Option<NativeTarget>, edge| {
            let route = if second_scope { route_b } else { route_a };
            let output = gate.project_programs(route, if down { physical } else { 0 }, 0,
                start + Duration::from_millis(ms));
            let unmapped = VirtualPadState { buttons: NativeTarget::X.mask(), ..Default::default() };
            let mut written = unmapped;
            output.apply(&mut written);
            let chord = match expected {
                Some(NativeTarget::A) => (NativeTarget::A.mask(), 255, 0),
                Some(NativeTarget::B) => (NativeTarget::B.mask(), 0, 255),
                None => (0, 0, 0),
                _ => unreachable!(),
            };
            assert_eq!((written.buttons, written.lt, written.rt),
                (unmapped.buttons | chord.0, chord.1, chord.2), "output at {ms} ms");
            let witnesses = gate.introduced_targets(unmapped, written);
            assert_eq!(witnesses[source as usize], edge, "source edge at {ms} ms");
            assert_eq!(witnesses.iter().flatten().count(), usize::from(edge.is_some()));
            edges.extend(edge);
            // As in the caller's successful-write path, only the written frame
            // becomes the next frame's previous state.
            gate.previous = Some(written);
        };
        use NativeTarget::{A, B};
        frame(0, false, false, None, None);
        frame(10, false, true, None, None);
        frame(259, false, true, None, None);
        frame(260, false, true, Some(A), Some(A));
        frame(260, false, true, Some(A), None);
        frame(270, false, false, None, None);

        // A long first hold must not arm the following short press.
        frame(280, false, true, None, None);
        frame(290, false, false, None, None);
        frame(290, false, false, None, None);
        frame(300, false, true, Some(B), Some(B));
        frame(300, false, true, Some(B), None);
        frame(310, false, false, None, None);
        // The second release must not seed an overlapping third press.
        frame(320, false, true, None, None);
        frame(330, false, false, None, None);
        frame(340, false, true, Some(B), Some(B));

        // Same source/device/config, but a different raw action set cancels
        // the active chord, not merely a pending tap.
        frame(341, true, true, None, None);
        frame(500, true, true, None, None);
        frame(600, true, true, None, None);
        frame(610, true, false, None, None);
        frame(620, true, true, None, None);
        frame(630, true, false, None, None);
        frame(640, true, true, Some(B), Some(B));
        frame(650, true, true, Some(B), None);

        // Regress to after the press instant but before the last sample:
        // the production route clock, not just press age, must neutralize.
        frame(645, true, true, None, None);
        frame(646, true, true, None, None);
        frame(655, true, false, None, None);
        frame(660, true, true, None, None);
        frame(670, true, false, None, None);
        frame(680, true, true, Some(B), Some(B));
        frame(690, true, false, None, None);
        frame(690, true, false, None, None);
        assert_eq!(edges, [A, B, B, B, B]);
    }

    #[test]
    fn w53_m49s_repeat_phase_and_long_clock_do_not_cross_action_set() {
        use super::super::{NativeCommandBank, NativeSource, NativeSourceGate};
        use crate::vpad::VirtualPadState;
        use NativeTarget::{A, B, X};

        let source = NativeSource::LtSoft;
        let physical = source.bit();
        let entries = std::collections::BTreeMap::new();
        let commands = NativeCommandBank::from([(
            source,
            NativeCommandProgram {
                commands: vec![
                    NativeCommand {
                        id: 1,
                        target: A,
                        activator: NativeActivator::HoldRepeat { period_ms: 100 },
                        subcommands: vec![NativeTarget::Lt],
                    },
                    NativeCommand {
                        id: 2,
                        target: B,
                        activator: NativeActivator::LongPress { hold_ms: 150 },
                        subcommands: vec![NativeTarget::Rt],
                    },
                ],
            },
        )]);
        // Only the raw action-set identity changes; endpoint, generation and
        // command programs are identical, including the repeat period.
        let first = serde_json::json!({"fixture_action_set": "one"});
        let second = serde_json::json!({"fixture_action_set": "two"});
        let route = |other| {
            let scope = if other { &second } else { &first };
            Some(((1, 2, 3, 4), Some(7), Some((scope, None)), &entries, &commands))
        };
        let raw = VirtualPadState { buttons: X.mask(), ..Default::default() };
        let start = Instant::now();
        let mut gate = NativeSourceGate::default();
        let mut frame = |ms, other, down, level, edge| {
            let projection = gate.project_programs(
                route(other),
                if down { physical } else { 0 },
                0,
                start + Duration::from_millis(ms),
            );
            let mut written = raw;
            projection.apply(&mut written);
            let (mask, lt, rt) = match level {
                Some(A) => (A.mask(), 255, 0),
                Some(B) => (B.mask(), 0, 255),
                None => (0, 0, 0),
                _ => unreachable!(),
            };
            assert_eq!(
                (written.buttons, written.lt, written.rt),
                (X.mask() | mask, lt, rt),
                "projection at {ms} ms, other={other}, down={down}",
            );
            let witnesses = gate.introduced_targets(raw, written);
            assert_eq!(witnesses[source as usize], edge, "edge at {ms} ms");
            assert_eq!(witnesses.iter().flatten().count(), usize::from(edge.is_some()));

            // Advance previous state only as the successful write path does.
            gate.previous = Some(written);
        };

        frame(0, false, false, None, None);
        frame(10, false, true, Some(A), Some(A));
        frame(59, false, true, Some(A), None);
        frame(60, false, true, None, None);
        frame(109, false, true, None, None);
        // Exactly when the old schedule would pulse, the set changes.
        frame(110, true, true, None, None);
        frame(110, true, true, None, None);
        frame(160, true, true, None, None);
        frame(310, true, true, None, None);
        frame(410, true, true, None, None);
        // Release and fresh press can share a frame timestamp; the duplicate
        // held sample is not a second action and the old hold age is gone.
        frame(410, true, false, None, None);
        frame(410, true, true, Some(A), Some(A));
        frame(410, true, true, Some(A), None);
        frame(459, true, true, Some(A), None);
        frame(460, true, true, None, None);
        frame(510, true, true, Some(A), Some(A));
        frame(559, true, true, Some(A), None);
        frame(560, true, true, Some(B), Some(B));
        // One same-timestamp short press/release still cannot inherit the long.
        frame(560, true, false, None, None);
        frame(560, true, true, Some(A), Some(A));
        frame(560, true, false, None, None);
        frame(710, true, false, None, None);
    }
}
