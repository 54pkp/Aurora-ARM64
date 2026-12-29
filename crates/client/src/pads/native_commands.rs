//! Deterministic ordinary NativeSource activators. No hardware or global
//! state is touched here; the admitted host supplies one monotonic sample.
use std::time::{Duration, Instant};
use super::{NativeActivator, NativeCommandProgram, NativeTarget, MAX_NATIVE_COMMANDS};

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

#[derive(Clone, Copy, Default)]
struct DoubleClock {
    first_release: Option<Instant>,
    second: bool,
}

/// A source has its own physical press instant. Double Press has independent
/// per-main-command pairing windows; long/repeat derive absolute elapsed
/// time, never frame count, enqueue/catch-up or the previous frame's budget.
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
        for (i, cmd) in program.commands.iter().enumerate() {
            let clock = &mut self.double[i];
            let active = match cmd.activator {
                NativeActivator::Press => down,
                NativeActivator::LongPress { hold_ms } => down && elapsed >= Duration::from_millis(u64::from(hold_ms)),
                NativeActivator::DoublePress { window_ms } => {
                    let window = Duration::from_millis(u64::from(window_ms));
                    if rising {
                        clock.second = clock.first_release.take().and_then(|at| age(now, at))
                            .is_some_and(|gap| gap <= window);
                    }
                    if falling {
                        // Nonoverlapping pairs: the second release cannot
                        // seed a third press. A long first hold is not a click.
                        clock.first_release = (!clock.second && elapsed <= window).then_some(now);
                        clock.second = false;
                    } else if !down && clock.first_release.is_some_and(|at| age(now, at).is_none_or(|gap| gap > window)) {
                        clock.first_release = None;
                    }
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
        if falling { self.pressed = None; }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::NativeCommand;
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
}
