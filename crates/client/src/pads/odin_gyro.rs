//! Read-only evidence for the Odin 3 managed Deck target without a native
//! SDL gamepad handle. Never a controller, calibration ticket or output lease.
pub(super) mod game;
pub(super) mod analog_consumer;
#[cfg(any(test,all(target_os = "linux",target_arch = "aarch64")))]
mod target_identity;

/// Compare an already verified local SDL Deck proof with the active
/// fallback reader's exact raw target, never with a name or ordinal. Its
/// independent non-reused connection and proof generation must still match.
/// This is only raw endpoint identity, not a same-owner action/guest grant.
#[cfg(all(target_os = "linux",target_arch = "aarch64"))]
pub(super) fn odin_gyro_matches_linux_target(
    reader_generation:u64, proof:&crate::pads::deck_uhid_identity::DeckProof,
    instance:u32,connection:u32,pad_generation:u32,
)->bool {
    managed::matches_linux_target(reader_generation,proof,instance,connection,pad_generation)
}

/// Separately compare the physical InputPlumber source with an already
/// opened, independently FD-backed evdev binding. Source is not target.
#[cfg(all(target_os = "linux",target_arch = "aarch64"))]
pub(super) fn odin_gyro_matches_linux_source(
    reader_generation:u64, candidate:&crate::pads::transport_origin::Binding,
)->bool {
    managed::matches_linux_source(reader_generation,candidate)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OdinGyroStatus {
    /// A managed route was identified but could not be verified or read.
    Unavailable,
    /// Bound and readable, waiting for distinct gyro data.
    Waiting,
    /// Recent consecutive reports contained changing gyro fields.
    Reporting,
}

/// Session-local zero-rate status. Activity-test and game-bias APIs use
/// separate estimates and permissions; neither grants a hardware clock or
/// persistent calibration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OdinGyroCalibration {
    Idle,
    /// Still awaiting fresh, changing gyro and gravity observations.
    Waiting,
    /// A movement interrupted the stationary interval.
    Moving,
    Sampling {
        collected: usize,
        target: usize,
    },
    Applied {
        offset_deg_s: [f32; 3],
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinGyroCalibrationAction {
    Inspect,
    Start,
    Cancel,
    Clear,
}

/// Does not start a reader or renew consent. Use alongside odin_gyro_sample.
/// Cancel leaves the last completed estimate intact. Clear discards it.
pub fn odin_gyro_calibration(
    generation: u64,
    action: OdinGyroCalibrationAction,
) -> Option<OdinGyroCalibration> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return managed::calibration(generation, action);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (generation, action);
        None
    }
}

/// A single changed rate report for the explicitly selected activity test.
/// Axes are the Deck protocol's X/Y/Z, not calibrated handset orientation.
/// host_event_ns is CLOCK_MONOTONIC at read readiness, never an IMU clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OdinGyroSample {
    pub generation: u64,
    /// Corrected only by an estimate completed in this activity test.
    pub degrees_per_second: [f32; 3],
    pub received_at: std::time::Instant,
    pub host_event_ns: u64,
}

/// Current verified reader generation, without requesting collection.
pub fn odin_gyro_generation() -> Option<u64> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return managed::generation();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    None
}

/// Withdraw this reader's test demand without affecting a replacement.
pub fn odin_gyro_end_test(generation: u64) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    managed::end_test(generation);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = generation;
}

/// Call only while the user-selected motion test is visible. Takes a report
/// at most once, never returns a cached value as a new event. Does not grant
/// a calibration, binding, controller identity or game-output capability.
pub fn odin_gyro_sample() -> Option<OdinGyroSample> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return managed::sample();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    None
}

/// Request status from the existing UI reader only. No I/O on the caller,
/// no reader startup and no data collection for a passive launcher alone.
/// Refresh while the status is visible. Demand expires after 500 ms.
pub fn odin_gyro_status() -> Option<OdinGyroStatus> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return managed::status();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    None
}

// Both a single game observation and its relative integration interval are
// bounded by host readiness. This is not a hardware IMU clock.
pub(super) const HOST_REPORT_WINDOW: std::time::Duration = std::time::Duration::from_millis(20);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) mod evidence {
    use super::{
        OdinGyroCalibration as State, OdinGyroCalibrationAction as Action, OdinGyroSample,
        OdinGyroStatus,
    };
    use crate::pads::GYRO_REPORT_MAX_AGE;
    use crate::pads::gyro::{CalibrationSampleOutcome, GyroCalibrator};
    use std::time::Duration;
    use std::time::Instant;

    use super::HOST_REPORT_WINDOW;

    /// The same accepted Deck input packet's raw game data. These axes are
    /// the target report's right-stick values, not a calibrated game-side
    /// physical frame. A nonzero small value is drift/input, never invented 0.
    #[derive(Clone, Copy)]
    pub(super) struct SameReportFields {
        pub(super) transport_sequence: u32,
        pub(super) right: [i16; 2], // XInput sign: +X right, +Y up
        pub(super) raw_degrees_per_second: [f32; 3],
        pub(super) trigger: crate::pads::gyro::GyroTriggerState,
        /// The existing sampler's distinct-IMU evidence. Forwarded identical
        /// rates may describe physical/activation state, not new motion.
        pub(super) motion_changed: bool,
    }

    #[derive(Clone, Copy)]
    pub(super) struct StampedSameReport {
        pub(super) generation: u64,
        pub(super) received_at: Instant,
        pub(super) host_event_ns: u64,
        /// Nonzero monotonic order of admitted same-report observations in
        /// this exact source grant. Keep the wrapping original counter in
        /// fields.transport_sequence; never pretend it is an IMU clock.
        pub(super) delivery_sequence: u64,
        pub(super) expires: Instant,
        pub(super) fields: SameReportFields,
    }

    impl StampedSameReport {
        pub(super) fn current(&self, generation: u64, now: Instant) -> bool {
            self.generation == generation && generation != 0 && self.host_event_ns != 0
                && self.delivery_sequence != 0
                && self.received_at <= now && now < self.expires
        }
    }

    // InputPlumber v0.83.0 drivers/steam_deck/hid_report.rs and
    // input/target/steam_deck.rs:poll(). The counter is incremented by
    // the transport, independently of IMU delivery. It is NOT a clock.
    #[derive(Default)]
    pub(super) struct Reports {
        drained: Option<Instant>,
        previous: Option<(u32, [i16; 3])>,
        changed: Option<Instant>,
        event: Option<[i16; 3]>,
        single: bool,
        pub(super) game_trigger: Option<crate::pads::gyro::GyroTriggerState>,
        same_report: Option<SameReportFields>,
        gravity: Option<[f32; 3]>,
        window_start: Option<Instant>,
    }

    impl Reports {
        // Caller retires the entire reader on any protocol, I/O or backlog failure.
        pub(super) fn drain(
            &mut self,
            input: &mut impl std::io::Read,
            start: Instant,
        ) -> Option<(OdinGyroStatus, Instant)> {
            self.drain_for_test(input, start, false)
        }

        pub(super) fn drain_for_test(
            &mut self,
            input: &mut impl std::io::Read,
            start: Instant,
            calibrating: bool,
        ) -> Option<(OdinGyroStatus, Instant)> {
            self.drain_mode(input, start, calibrating, None)
        }

        pub(super) fn drain_game(
            &mut self,
            input: &mut impl std::io::Read,
            start: Instant,
            config: crate::pads::gyro::GyroConfig,
        ) -> Option<(OdinGyroStatus, Instant)> {
            self.drain_game_calibrating(input, start, config, false)
        }

        pub(super) fn drain_game_calibrating(
            &mut self,
            input: &mut impl std::io::Read,
            start: Instant,
            config: crate::pads::gyro::GyroConfig,
            calibrating: bool,
        ) -> Option<(OdinGyroStatus, Instant)> {
            self.drain_mode(input, start, calibrating, Some(config))
        }

        // A live actual single report, even when its axes have not changed.
        // Neutral placeholders and backlogs cannot extend a game bias grant.
        pub(super) fn single_source(&self) -> bool {
            self.single && self.previous.is_some_and(|(_, axes)| axes != [0; 3])
        }

        fn drain_mode(
            &mut self,
            input: &mut impl std::io::Read,
            start: Instant,
            calibrating: bool,
            game: Option<crate::pads::gyro::GyroConfig>,
        ) -> Option<(OdinGyroStatus, Instant)> {
            use std::io::ErrorKind;
            // The previous complete drain bounds the age conservatively.
            // Drop the initial queue and any backlog after a scheduling stall.
            let since = self.drained.filter(|at| {
                start
                    .checked_duration_since(*at)
                    .is_some_and(|age| age < GYRO_REPORT_MAX_AGE)
            });
            if since.is_none() {
                *self = Self::default();
            }
            // Only the active game lease can select a control gate.
            self.game_trigger = None;
            self.same_report = None;
            // Only explicit zero estimation needs the
            // gravity triple in the same report, only until observation.
            self.gravity = None;
            self.event = None;
            let mut bytes = [0; 65];
            for count in 0..128 {
                match input.read(&mut bytes) {
                    Ok(64) if bytes[..4] == [1, 0, 9, 64] => {
                        if count == 0
                            && since.is_some()
                            && let Some(c) = game
                        {
                            self.game_trigger = super::game::gate(c, &bytes[..64]);
                        }
                        if calibrating && count == 0 && since.is_some() {
                            // InputPlumber v0.83.0 drivers/steam_deck/{hid_report,mod}.rs:
                            // signed +/-2g, 16384 LSB/g; target stores X, -Z, Y.
                            let [x, neg_z, y] = [24usize, 26, 28].map(|i| {
                                f32::from(i16::from_le_bytes([bytes[i], bytes[i + 1]])) / 16384.
                            });
                            self.gravity = Some([x, y, -neg_z]);
                        }
                        let prior_imu = self.previous.is_some_and(|(_, rate)| rate != [0; 3]);
                        if let Some(at) = since
                            && !self.accept(&bytes[..64], at)
                        {
                            return None;
                        }
                        if count == 0 && !calibrating && since.is_some() && prior_imu
                            && let (Some(trigger), Some((seq, rate))) = (self.game_trigger, self.previous)
                            && rate != [0; 3]
                        {
                            // Public InputPlumber v0.83.0 hid_report.rs defines
                            // signed LE right-stick X/Y at B52..55; target
                            // steam_deck.rs encodes the inverted hardware Y
                            // range, so this raw +Y is already up. No extra
                            // inversion or deadzone, and reject out-of-range
                            // -32768 instead of clipping or inventing neutral.
                            if let Some(right) = super::analog_consumer::packet_right(&bytes) {
                                self.same_report = Some(SameReportFields {
                                    transport_sequence: seq, right, raw_degrees_per_second: degrees(rate),
                                    trigger, motion_changed: self.event.is_some(),
                                });
                            }
                        } else if count != 0 {
                            self.same_report = None;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        // Readiness timestamps cannot be assigned to each
                        // member of a backlog. Require exactly one packet.
                        self.single = count == 1;
                        if self.previous.is_none_or(|(_, raw)| raw == [0; 3]) {
                            self.game_trigger = None;
                            self.same_report = None;
                        }
                        if !self.single {
                            self.event = None;
                            self.gravity = None;
                            self.game_trigger = None;
                            self.same_report = None;
                        }
                        self.window_start = since;
                        self.drained = Some(start);
                        return Some(self.status(start));
                    }
                    _ => { self.same_report = None; return None; }
                }
            }
            self.same_report = None;
            None
        }

        fn discard_game_motion(&mut self) {
            self.game_trigger = None;
            self.same_report = None;
            self.event = None;
        }

        pub(super) fn quiet(&mut self, wait_started: Instant) {
            self.single = false;
            self.event = None;
            self.gravity = None;
            self.game_trigger = None;
            self.same_report = None;
            self.window_start = None;
            match self.drained {
                Some(last) if wait_started >= last => self.drained = Some(wait_started),
                Some(_) => *self = Self::default(),
                None => {}
            }
        }

        pub(super) fn accept(&mut self, bytes: &[u8], since: Instant) -> bool {
            if bytes.len() != 64 || bytes[..4] != [1, 0, 9, 64] {
                *self = Self::default();
                return false;
            }
            let seq = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            let axes = [30usize, 32, 34].map(|i| i16::from_le_bytes([bytes[i], bytes[i + 1]]));
            if let Some((last, prior)) = self.previous.replace((seq, axes)) {
                if last.wrapping_add(1) != seq {
                    *self = Self::default();
                    return false;
                }
                // Do not treat a device reset to neutral or a constant
                // placeholder report as proof of ongoing motion input.
                if axes != prior && axes != [0; 3] && prior != [0; 3] {
                    self.changed = Some(since);
                    self.event = Some(axes);
                }
            }
            true
        }

        pub(super) fn status(&self, now: Instant) -> (OdinGyroStatus, Instant) {
            if let Some(at) = self.changed
                && now
                    .checked_duration_since(at)
                    .is_some_and(|age| age < GYRO_REPORT_MAX_AGE)
            {
                return (OdinGyroStatus::Reporting, at);
            }
            (OdinGyroStatus::Waiting, now)
        }
    }

    /// A game poll may reread status without a new sample. Only a genuine
    /// observation supplies Reporting's timestamp; no game receipt outlives
    /// the original owner lease.
    pub(super) fn game_status_receipt(
        status: Option<(OdinGyroStatus, Instant)>,
        now: Instant,
        lease_expires: Instant,
    ) -> (OdinGyroStatus, Instant) {
        let (value, at) = status.unwrap_or((OdinGyroStatus::Waiting, now));
        (value, (at + GYRO_REPORT_MAX_AGE).min(lease_expires))
    }

    // InputPlumber v0.83.0 drivers/steam_deck/mod.rs and
    // input/target/steam_deck.rs encode x, -z, y as pitch, yaw, roll.
    // Widen before negation so i16::MIN maps to +2000 without overflow.
    fn degrees([pitch, yaw, roll]: [i16; 3]) -> [f32; 3] {
        [f32::from(pitch), f32::from(roll), -f32::from(yaw)].map(|v| v * (2000.0 / 32768.0))
    }

    struct Window {
        first_rate: [f32; 3],
        first_g: [f32; 3],
        last_g: [f32; 3],
        last_at: Instant,
    }

    pub(super) struct Estimate {
        meter: GyroCalibrator,
        state: State,
        started: Option<Instant>,
        window: Option<Window>,
    }

    impl Default for Estimate {
        fn default() -> Self {
            Self {
                meter: GyroCalibrator::new(true),
                state: State::Idle,
                started: None,
                window: None,
            }
        }
    }

    fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
        (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
    }

    impl Estimate {
        pub(super) fn begin_game(&mut self, now: Instant) {
            // A new game request never seeds from the test's committed bias.
            *self = Self::default();
            self.started = Some(now);
            self.interrupt(State::Waiting);
        }

        pub(super) fn game_state(&self) -> State {
            self.state
        }

        fn interrupt(&mut self, state: State) {
            self.window = None;
            self.meter.cancel();
            self.state = state;
        }

        fn expire(&mut self, now: Instant) {
            if self
                .window
                .as_ref()
                .is_some_and(|w| {
                    now.checked_duration_since(w.last_at)
                        .is_none_or(|age| age >= GYRO_REPORT_MAX_AGE)
                })
            {
                self.interrupt(State::Waiting);
            }
        }

        // Feed the existing calibrator only a continuous quiet interval.
        // Keep checking every packet for motion, including those arriving
        // faster than the estimation cadence. Never count held values.
        fn observe(&mut self, reports: &mut Reports, since: Instant, ready: Instant) {
            let Some(started) = self.started else { return };
            self.expire(ready);
            let Some(g) = reports
                .gravity
                .take()
                .filter(|_| since >= started && reports.single)
            else {
                self.interrupt(State::Waiting);
                return;
            };
            let Some((_, raw)) = reports
                .previous
                .filter(|(_, r)| *r != [0; 3] && g != [0.; 3])
            else {
                self.interrupt(State::Waiting);
                return;
            };
            let rate = degrees(raw);
            // Conservative display-only acceptance: near 1 g, low angular
            // speed and bounded excursions from the initial resting pose.
            if (distance(g, [0.; 3]) - 1.).abs() > 0.05
                || distance(rate, [0.; 3]) > crate::pads::gyro::MAX_ZERO_RATE_DEG_S
                || self.window.as_ref().is_some_and(|w| {
                    distance(w.first_rate, rate) > 0.5 || distance(w.first_g, g) > 0.02
                })
            {
                self.interrupt(State::Moving);
                return;
            }
            if reports.event.is_none() {
                return;
            }
            let Some(window) = self.window.as_mut() else {
                if self.meter.start().is_ok() {
                    self.window = Some(Window {
                        first_rate: rate,
                        first_g: g,
                        last_g: g,
                        last_at: ready,
                    });
                }
                return;
            };
            // 120 distinct observations spaced >= 16 ms (~2s minimum).
            // A changing gyro alone cannot prove an active gravity channel.
            if window.last_g == g
                || ready
                    .checked_duration_since(window.last_at)
                    .is_none_or(|age| age < Duration::from_millis(16))
            {
                return;
            }
            window.last_g = g;
            window.last_at = ready;
            match self.meter.push_sample(rate) {
                Ok(CalibrationSampleOutcome::Accepted { collected, target }) => {
                    self.state = State::Sampling { collected, target }
                }
                Ok(CalibrationSampleOutcome::Completed(bias)) => {
                    self.state = State::Applied {
                        offset_deg_s: bias.offset_deg_s,
                    };
                    self.started = None;
                    self.window = None;
                }
                _ => self.interrupt(State::Moving),
            }
        }
    }

    #[derive(Default)]
    pub(super) struct HostEvents {
        retired: bool,
        estimate: Estimate,
        // Reader wakeups, empty polls and neutral placeholders cannot keep an
        // activity-test calibration alive across a break in sensor reports.
        test_last_source: Option<Instant>,
        generation: Option<u64>,
        last: Option<(Instant, u64)>,
        sample: Option<(OdinGyroSample, Instant)>, // sample and its exclusive deadline
        same_report: Option<StampedSameReport>,
        same_sequence: u64,
    }

    impl HostEvents {
        pub(super) fn calibrating(&self) -> bool {
            !self.retired && self.estimate.started.is_some()
        }

        fn fail_closed(&mut self, reports: &mut Reports, estimate: Option<&mut Estimate>) {
            self.retired = true;
            self.estimate = Estimate::default();
            self.test_last_source = None;
            self.sample = None;
            self.same_report = None;
            reports.single = false;
            reports.gravity = None;
            reports.discard_game_motion();
            if let Some(estimate) = estimate {
                *estimate = Estimate::default();
            }
        }

        fn expire_test_source(&mut self, now: Instant) {
            if self.test_last_source.is_some_and(|last|
                now.checked_duration_since(last).is_none_or(|age| age >= GYRO_REPORT_MAX_AGE))
            {
                let requested = self.estimate.started;
                self.estimate = Estimate::default();
                if requested.is_some() {
                    self.estimate.started = Some(now);
                    self.estimate.interrupt(State::Waiting);
                }
                self.sample = None;
                self.test_last_source = None;
            }
        }

        pub(super) fn control(&mut self, action: Action, now: Instant) -> State {
            if self.retired {
                return State::Idle;
            }
            self.expire_test_source(now);
            let e = &mut self.estimate;
            e.expire(now);
            match action {
                Action::Start if e.started.is_none() => {
                    e.started = Some(now);
                    e.interrupt(State::Waiting);
                }
                Action::Cancel if e.started.is_some() => {
                    let bias = e.meter.bias();
                    e.started = None;
                    e.interrupt(if bias.calibrated {
                        State::Applied {
                            offset_deg_s: bias.offset_deg_s,
                        }
                    } else {
                        State::Idle
                    });
                }
                Action::Clear => {
                    *e = Estimate::default();
                    self.sample = None;
                }
                _ => {}
            }
            e.state
        }

        pub(super) fn observe(
            &mut self,
            reports: &mut Reports,
            generation: u64,
            ready: Instant,
            ns: u64,
            drained_at: Instant,
        ) -> bool {
            self.observe_mode(reports, generation, ready, ns, drained_at, false, None)
        }

        // Reuse the exact same raw stationary acceptance and host readiness
        // guards, but never correct or seed a game report from the activity
        // test's estimate. The caller owns a distinct authorized estimator.
        pub(super) fn observe_game(
            &mut self,
            reports: &mut Reports,
            generation: u64,
            ready: Instant,
            ns: u64,
            drained_at: Instant,
            estimate: Option<&mut Estimate>,
        ) -> bool {
            self.observe_mode(reports, generation, ready, ns, drained_at, true, estimate)
        }

        #[allow(clippy::too_many_arguments)]
        fn observe_mode(
            &mut self,
            reports: &mut Reports,
            generation: u64,
            ready: Instant,
            ns: u64,
            drained_at: Instant,
            game: bool,
            estimate: Option<&mut Estimate>,
        ) -> bool {
            // Packet-local: never carry an unconsumed earlier analog source
            // into a new observe, including activity-only or invalid calls.
            self.same_report = None;
            let read_window = reports.window_start;
            let drain_age = drained_at.checked_duration_since(ready);
            if self.retired
                || generation == 0
                || self.generation.is_some_and(|old| old != generation)
                || ns == 0
                || self.last.is_some_and(|(at, stamp)| ready <= at || ns <= stamp)
                || read_window.is_some_and(|since| since > ready)
                || drain_age.is_none_or(|age| age > HOST_REPORT_WINDOW)
            {
                // A bad clock/generation or slow/inverted drain is not a
                // recoverable pause. Permanently retire this event stream and
                // never hand its trigger, calibration or sequence back.
                self.fail_closed(reports, estimate);
                return false;
            }
            let gap = self.last.map(|(at, _)| ready - at);
            let since = read_window.filter(|&at| {
                ready - at <= HOST_REPORT_WINDOW
                    && gap.is_none_or(|age| age < GYRO_REPORT_MAX_AGE)
                    && (!game || drain_age.is_some_and(|age| age < HOST_REPORT_WINDOW))
            });
            if !game && since.is_none() {
                self.fail_closed(reports, estimate);
                return false;
            }

            self.generation = Some(generation);
            self.last = Some((ready, ns));
            let Some(since) = since else {
                // A monotonic pause on the same verified game reader is a
                // boundary, not an unplug. Quiet polls bound queue readiness
                // but cannot refresh the previous actual game packet. Keep
                // the reader, and tell the existing consumer to cancel and
                // re-arm from later reports rather than replay this packet.
                self.sample = None;
                reports.single = false;
                reports.gravity = None;
                reports.discard_game_motion();
                if let Some(estimate) = estimate {
                    estimate.interrupt(State::Waiting);
                }
                return true;
            };

            if game {
                if let Some(estimate) = estimate {
                    estimate.observe(reports, since, ready);
                }
                // Game delivery is packet-local. A still-credible stationary
                // observation must not bridge a missing mouse interval or
                // carry a held physical gate across the output boundary.
                self.sample = None;
                if gap.is_some_and(|age| age >= HOST_REPORT_WINDOW) {
                    reports.discard_game_motion();
                }
            } else {
                self.expire_test_source(ready);
                // A counter-only repeat proves the Deck target is still alive,
                // not that its physical gyro is still producing new data.
                if reports.single_source() && reports.event.is_some() {
                    self.test_last_source = Some(ready);
                }
                self.estimate.observe(reports, since, ready);
            }
            if game && reports.single_source() && reports.game_trigger.is_some()
                && let Some(fields) = reports.same_report.take()
                && reports.previous.is_some_and(|(seq, _)| seq == fields.transport_sequence)
            {
                let expires = (since + GYRO_REPORT_MAX_AGE).min(ready + HOST_REPORT_WINDOW);
                if drained_at < expires && let Some(sequence) = self.same_sequence.checked_add(1) {
                    self.same_sequence = sequence;
                    self.same_report = Some(StampedSameReport {
                        generation, received_at: ready, host_event_ns: ns, delivery_sequence: sequence, expires, fields,
                    });
                }
            }
            // Discard any unconsumed observation on a backlog or neutral
            // transition. Identical forwarded frames never renew it.
            if !reports.single || reports.previous.is_none_or(|(_, axes)| axes == [0; 3]) {
                self.sample = None;
            } else if let Some(raw) = reports.event.take() {
                let expires = since + GYRO_REPORT_MAX_AGE;
                let expires = if game {
                    expires.min(ready + HOST_REPORT_WINDOW)
                } else {
                    expires
                };
                self.sample = Some((
                    OdinGyroSample {
                        generation,
                        degrees_per_second: if game {
                            degrees(raw)
                        } else {
                            self.estimate.meter.bias().apply(degrees(raw))
                        },
                        received_at: ready,
                        host_event_ns: ns,
                    },
                    expires,
                ));
            }
            true
        }

        pub(super) fn take_same_report(&mut self, generation: u64, now: Instant) -> Option<StampedSameReport> {
            (!self.retired).then(|| self.same_report.take().filter(|report| report.current(generation, now))).flatten()
        }

        pub(super) fn discard_same_report(&mut self) { self.same_report = None; }

        /// Explicit control revision on the same reader is a packet boundary,
        /// not a replacement transport. Discard any pending mouse or analog
        /// packet and gate without resetting the monotonic clocks/sequence.
        /// A caller may drain the pre-boundary queue in passive mode and call
        /// this again; the next real game read must be newer.
        pub(super) fn discard_game_boundary(&mut self, reports: &mut Reports) {
            self.sample = None;
            self.same_report = None;
            reports.single = false;
            reports.gravity = None;
            reports.discard_game_motion();
        }

        // Inspect exactly the same, still-live IMU observation as take(),
        // without consuming a game sample or granting an output capability.
        pub(super) fn current_sample(&self, generation: u64, now: Instant) -> Option<OdinGyroSample> {
            if self.retired {
                return None;
            }
            let (event, expires) = self.sample?;
            (event.generation == generation && event.received_at <= now && now < expires)
                .then_some(event)
        }

        pub(super) fn take(&mut self, generation: u64, now: Instant) -> Option<OdinGyroSample> {
            let event = self.current_sample(generation, now);
            self.sample = None;
            event
        }
    }

    pub(in crate::pads) fn matched_sources(paths: &str, pads: &str, buttons: &str) -> bool {
        let mut fields = paths.split_ascii_whitespace();
        if fields.next() != Some("as") || fields.next() != Some("3") {
            return false;
        }
        let Some(mut paths) = fields
            .map(|p| p.strip_prefix('"')?.strip_suffix('"'))
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let mut expected = [pads, buttons, "/dev/fastrpc-adsp-secure"];
        expected.sort_unstable();
        paths.sort_unstable();
        paths == expected && pads != buttons
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod managed {
    use super::{
        OdinGyroSample, OdinGyroStatus,
        evidence::{HostEvents, Reports, game_status_receipt, matched_sources},
        target_identity::{self, ReaderSource, Topology},
    };
    use crate::pads::{
        GYRO_REPORT_MAX_AGE,
        deck_uhid_identity::{DeckProof,DeckHidraw, DeckTarget, deck_target_with, numbered},
        platform::{inputplumber_read, named_platform_event, probe_deck_hidraw},
        transport_origin::{Binding,EventEndpoint,event_endpoint},
    };
    use std::{
        fs::{self, File},
        os::fd::AsRawFd,
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        path::Path,
        sync::{
            Arc, Mutex, Weak,
            atomic::{AtomicU64, Ordering},
            mpsc,
        },
        time::{Duration, Instant},
    };

    const RECHECK: Duration = Duration::from_millis(900);
    const LEASE: Duration = Duration::from_millis(1800);
    static DEMAND: Mutex<Option<Instant>> = Mutex::new(None);
    type VerifiedIdentity=Topology<DeckHidraw,EventEndpoint>;
    type Observation = (OdinGyroStatus, Instant, Option<u64>, Option<Arc<ReaderSource>>, Instant);
    struct Observed {
        value: OdinGyroStatus,
        expires: Instant,
        generation: Option<u64>,
        identity: Option<(Arc<VerifiedIdentity>,Instant)>,
        source: Option<Arc<ReaderSource>>,
        published_at: Instant,
    }
    static OBSERVED: Mutex<Option<Observed>> = Mutex::new(None);

    pub(super) fn status() -> Option<OdinGyroStatus> {
        *DEMAND.try_lock().ok()? = Some(Instant::now());
        let observed=OBSERVED.try_lock().ok()?;
        let observed=observed.as_ref()?;
        (Instant::now() < observed.expires).then_some(observed.value)
    }

    pub(super) fn generation() -> Option<u64> {
        let observed=OBSERVED.lock().ok()?;
        let observed=observed.as_ref()?;
        observed.generation.filter(|_| observed.value != OdinGyroStatus::Unavailable
            && Instant::now() < observed.expires)
    }

    // Read-only, no DEMAND, no device query. A successful metadata read is
    // not permission to consume this source's input or write to a pad.
    pub(super) fn current_source(generation: u64, now: Instant) -> Option<(Arc<ReaderSource>, Instant)> {
        let observed = OBSERVED.try_lock().ok()?;
        let observed = observed.as_ref()?;
        current_identity(observed, generation, now)?;
        let source = observed.source.as_ref()?;
        (observed.published_at <= now && now < observed.expires && source.is_live(generation))
            .then(|| (source.clone(), observed.expires))
    }

    // No demand renewal or I/O. Identity and status are published under the
    // same lock, so a retired generation cannot borrow the next reader's
    // target or receive its source witness.
    fn current_identity(observed:&Observed,generation:u64,now:Instant)->Option<&VerifiedIdentity> {
        let (identity,checked)=observed.identity.as_ref()?;
        (observed.source.as_ref().is_some_and(|source| source.is_live(generation))
            && observed.published_at <= now && observed.value!=OdinGyroStatus::Unavailable
            && target_identity::current(generation,observed.generation,*checked,observed.expires,now))
            .then_some(identity.as_ref())
    }

    pub(super) fn matches_linux_target(generation:u64,proof:&DeckProof,
        instance:u32,connection:u32,pad_generation:u32)->bool {
        let now=Instant::now();
        if instance==0||connection==0||pad_generation==0
            ||proof.generation(instance,connection,now)!=Some(pad_generation) {
            return false;
        }
        let Some(candidate)=proof.candidate() else{return false;};
        let Ok(observed)=OBSERVED.try_lock() else{return false;};
        let Some(observed)=observed.as_ref() else{return false;};
        current_identity(observed,generation,now)
            .is_some_and(|identity| identity.raw==candidate.raw)
    }

    pub(super) fn matches_linux_source(generation:u64,candidate:&Binding)->bool {
        let Ok(observed)=OBSERVED.try_lock() else{return false;};
        let Some(observed)=observed.as_ref() else{return false;};
        let now=Instant::now();
        current_identity(observed,generation,now)
            .is_some_and(|identity|candidate.matches_open_endpoint(&identity.gamepad,now))
    }

    fn retire_identity(generation:u64) {
        if let Ok(mut slot)=OBSERVED.lock()
            && let Some(observed)=slot.as_mut()
            && observed.generation==Some(generation)
        {
            observed.identity=None;
        }
    }

    fn publish(value: Option<Observation>,
        identity:Option<(Arc<VerifiedIdentity>,Instant)>) {
        if let Ok(mut observed) = OBSERVED.lock() {
            *observed = value.map(|(value,expires,generation,source,published_at)|Observed{
                value,expires,generation,identity,source,published_at,
            });
        }
    }

    fn unique_raw() -> Option<DeckHidraw> {
        let mut found = None;
        for entry in fs::read_dir("/sys/devices/virtual/misc/uhid").ok()? {
            let entry = entry.ok()?;
            if !crate::pads::deck_uhid_identity::deck_uhid_parent_name(entry.file_name().to_str()?)
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            let first = fs::read_dir(entry.path().join("hidraw"))
                .ok()?
                .next()?
                .ok()?;
            if !numbered(first.file_name().to_str()?, "hidraw") {
                return None;
            }
            found = Some(probe_deck_hidraw(
                &Path::new("/dev").join(first.file_name()),
            )?);
        }
        found
    }

    // Retain only the exact target-list and deck object already read by the
    // existing deck_target_with proof. Avoid a second full discovery pass.
    struct TargetWitness { paths:String, object:String }

    fn initial_target() -> Option<(DeckTarget,Option<TargetWitness>)> {
        use std::cell::RefCell;
        let paths=RefCell::new(None);
        let object=RefCell::new(None);
        let target=deck_target_with(|args|{
            let value=inputplumber_read(args)?;
            match args {
                ["get-property",_, "/org/shadowblip/InputPlumber/CompositeDevice0",
                    "org.shadowblip.Input.CompositeDevice","TargetDevices"]=>{
                    *paths.borrow_mut()=Some(value.clone());
                }
                ["get-property",_,path,"org.shadowblip.Input.Target","DeviceType"]
                    if value.trim()==r#"s "deck-uhid""#=>{
                    *object.borrow_mut()=Some((*path).to_owned());
                }
                _=>{}
            }
            Some(value)
        })?;
        let witness=paths.into_inner().zip(object.into_inner())
            .map(|(paths,object)|TargetWitness{paths,object});
        Some((target,witness))
    }

    fn prove(target: DeckTarget,witness:Option<TargetWitness>,started:Instant)
        -> Option<(DeckHidraw, DeckTarget, bool,Option<Arc<VerifiedIdentity>>)> {
        let raw = unique_raw()?;
        let property = |key| {
            inputplumber_read(&[
                "get-property",
                &target.owner,
                "/org/shadowblip/InputPlumber/CompositeDevice0",
                "org.shadowblip.Input.CompositeDevice",
                key,
            ])
        };
        let node = |name| {
            named_platform_event(Path::new("/sys/class/input"), Path::new("/dev/input"), name)
        };
        let (buttons,buttons_input) = node("gpio-keys-paddles")?;
        let (pad,pad_input) = node("AYN Odin3 Gamepad")?;
        let source_before=event_endpoint(&pad,&pad_input)
            .zip(event_endpoint(&buttons,&buttons_input));
        let paths = property("SourceDevicePaths")?;
        let caps = property("Capabilities")?;
        // Optional, stronger identity evidence within the existing proof
        // worker. This never opens another input or changes the old gyro
        // status route if the extra identity cannot be established.
        let source_after=source_before.as_ref().and_then(|_|{
            let witness=witness.as_ref()?;
            // Each existing busctl query has a 300 ms timeout. Leave the
            // original source/owner recheck budget intact; omit this optional
            // binding rather than keep an identity past the reader lease.
            let optional_read=|args:&[&str]|{
                (started.elapsed()<Duration::from_millis(750))
                    .then(||inputplumber_read(args)).flatten()
            };
            let optional_property=|key|optional_read(&[
                "get-property",&target.owner,"/org/shadowblip/InputPlumber/CompositeDevice0",
                "org.shadowblip.Input.CompositeDevice",key]);
            let target_caps=optional_property("TargetCapabilities")?;
            // Recheck the exact object and complete list already validated
            // by the original unique deck proof (no object-name inference).
            let same_target=optional_property("TargetDevices")?.trim()==witness.paths.trim()
                && optional_read(&["get-property",&target.owner,&witness.object,
                    "org.shadowblip.Input.Target","DeviceType"])?.trim()==r#"s "deck-uhid""#
                && optional_property("Capabilities")?.trim()==caps.trim()
                && optional_property("TargetCapabilities")?.trim()==target_caps.trim();
            if node("AYN Odin3 Gamepad")? != (pad.clone(),pad_input.clone())
                || node("gpio-keys-paddles")? != (buttons.clone(),buttons_input.clone()){
                return None;
            }
            let gamepad=event_endpoint(&pad,&pad_input)?;
            let paddles=event_endpoint(&buttons,&buttons_input)?;
            Some((gamepad,paddles,target_caps,same_target))
        });
        let has_gravity = caps
            .split_ascii_whitespace()
            .any(|p| p == "\"Accelerometer:Center\"");
        if !matched_sources(&paths, pad.to_str()?, buttons.to_str()?)
            || !caps
                .split_ascii_whitespace()
                .any(|p| p == "\"Gyroscope:Center\"")
            || property("SourceDevicePaths")?.trim() != paths.trim()
            || inputplumber_read(&[
                "call",
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetNameOwner",
                "s",
                "org.shadowblip.InputPlumber",
            ])?
            .trim()
                != format!("s \"{}\"", target.owner)
        {
            return None;
        }
        let raw_after=unique_raw()?;
        if raw_after!=raw{return None;}
        let identity=source_before.zip(source_after).and_then(|((gamepad,paddles),
            (after_pad,after_paddles,target_caps,same_target))|
            target_identity::verified(
                Topology{raw:raw.clone(),gamepad,paddles},
                &Topology{raw:raw_after,gamepad:after_pad,paddles:after_paddles},
                same_target,&caps,&target_caps)).map(Arc::new);
        Some((raw, target, has_gravity,identity))
    }

    static TEST_REQUEST: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
    static STREAM: Mutex<Option<Weak<Mutex<Stream>>>> = Mutex::new(None);

    pub(super) fn sample() -> Option<OdinGyroSample> {
        let now = Instant::now();
        *DEMAND.try_lock().ok()? = Some(now);
        let expected = generation()?;
        let prior = TEST_REQUEST.try_lock().ok()?.replace((expected, now));
        if !prior.is_some_and(|(g, last)| {
            g == expected
                && now
                    .checked_duration_since(last)
                    .is_some_and(|age| age < GYRO_REPORT_MAX_AGE)
        }) {
            return None;
        }
        let shared = STREAM.try_lock().ok()?.as_ref()?.upgrade()?;
        let mut stream = shared.try_lock().ok()?;
        let generation = stream.generation;
        if generation == expected && stream.active(now) {
            stream.events.take(generation, now)
        } else {
            None
        }
    }

    pub(super) fn calibration(
        expected: u64,
        action: super::OdinGyroCalibrationAction,
    ) -> Option<super::OdinGyroCalibration> {
        let shared = STREAM.lock().ok()?.as_ref()?.upgrade()?;
        let mut stream = shared.lock().ok()?;
        if expected != stream.generation
            || generation()? != expected
            || !stream.has_gravity
            || !stream.active(Instant::now())
        {
            return None;
        }
        Some(stream.events.control(action, Instant::now()))
    }

    pub(super) fn end_test(generation: u64) {
        if let Ok(mut request) = TEST_REQUEST.lock()
            && request.is_some_and(|(id, _)| id == generation)
        {
            *request = None;
        }
        let shared = STREAM.lock().ok().and_then(|slot| slot.as_ref()?.upgrade());
        if let Some(shared) = shared
            && let Ok(mut stream) = shared.lock()
            && stream.generation == generation
        {
            stream.stop();
        }
    }

    struct Stream {
        generation: u64,
        deadline: Instant,
        has_gravity: bool,
        events: HostEvents,
        status: (OdinGyroStatus, Instant),
        stopped: bool,
    }

    impl Stream {
        fn active(&self, now: Instant) -> bool {
            !self.stopped
                && self.deadline > now
                && TEST_REQUEST.lock().is_ok_and(|request| {
                    request.is_some_and(|(generation, at)| {
                        generation == self.generation && at.elapsed() < GYRO_REPORT_MAX_AGE
                    })
                })
        }

        fn stop(&mut self) {
            self.stopped = true;
            self.events = HostEvents::default();
        }
    }

    fn run_events(mut file: File, raw: &DeckHidraw, shared: &Mutex<Stream>) -> Option<()> {
        let mut reports = Reports::default();
        {
            let state = shared.lock().ok()?;
            if !state.active(Instant::now()) || !Reader::readable(raw) {
                return None;
            }
            // Discard everything predating selection and establish EAGAIN.
            reports.drain(&mut file, Instant::now())?;
        }
        loop {
            let mut fd = libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Only this worker waits. The existing host reader never blocks
            // on HID arrival. No collection while the test is not selected.
            let wait_started = Instant::now();
            // SAFETY: a single initialized pollfd, borrowed only for the
            // syscall. EINTR is not an empty-queue proof.
            let n = unsafe { libc::poll(&mut fd, 1, 8) };
            let ready = Instant::now();
            let ns = crate::pads::platform::motion_monotonic_ns()?;
            let mut state = shared.lock().ok()?;
            if !state.active(Instant::now()) || !Reader::readable(raw) {
                return None;
            }
            if n == 0 {
                // A poll timeout proves no report was ready at the start
                // of this wait, but is never itself a sensor observation.
                reports.quiet(wait_started);
                state.status = reports.status(ready);
                continue;
            }
            if n != 1 || fd.revents != libc::POLLIN {
                return None;
            }
            let status = reports.drain_for_test(&mut file, ready, state.events.calibrating())?;
            let after = Instant::now();
            if !state.active(after) || !Reader::readable(raw) {
                return None;
            }
            let generation = state.generation;
            if !state
                .events
                .observe(&mut reports, generation, ready, ns, after)
            {
                // Never rebase or replay a stalled delivery. A new reader must qualify.
                return None;
            }
            state.status = status;
        }
    }

    struct Reader {
        generation: u64,
        raw: DeckHidraw,
        source: Arc<ReaderSource>,
        file: File,
        proven: Instant,
        has_gravity: bool,
        identity: Option<Arc<VerifiedIdentity>>,
        reports: Reports,
        stream: Option<Arc<Mutex<Stream>>>,
        lane: super::game::Lane,
    }

    impl Reader {
        fn open(
            raw: DeckHidraw,
            target: DeckTarget,
            proven: Instant,
            has_gravity: bool,
            identity: Option<Arc<VerifiedIdentity>>,
        ) -> Option<Self> {
            if proven.elapsed() >= LEASE || probe_deck_hidraw(&raw.device)? != raw {
                return None;
            }
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(&raw.device)
                .ok()?;
            let meta = file.metadata().ok()?;
            if !meta.file_type().is_char_device()
                || (meta.dev(), meta.ino(), meta.rdev()) != raw.node_key
                || probe_deck_hidraw(&raw.device)? != raw
            {
                return None;
            }
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let generation = NEXT
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .ok()?;
            Some(Self {
                generation,
                source: ReaderSource::new(generation, raw.clone(), target),
                raw,
                file,
                proven,
                has_gravity,
                identity,
                stream: None,
                lane: Default::default(),
                reports: Reports::default(),
            })
        }

        fn current(&self) -> bool {
            self.proven.elapsed() < LEASE && Self::readable(&self.raw)
        }

        fn readable(raw: &DeckHidraw) -> bool {
            use std::os::unix::ffi::OsStrExt;
            let Ok(path) = std::ffi::CString::new(raw.device.as_os_str().as_bytes()) else {
                return false;
            };
            // SAFETY: path is NUL-terminated, borrowed only for this call.
            if unsafe {
                libc::faccessat(
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    libc::R_OK,
                    libc::AT_EACCESS | libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                return false;
            }
            let Ok(meta) = fs::symlink_metadata(&raw.device) else {
                return false;
            };
            meta.file_type().is_char_device()
                && (meta.dev(), meta.ino(), meta.rdev()) == raw.node_key
        }

        fn stop_test(&mut self) {
            if let Some(shared) = self.stream.take() {
                if let Ok(mut stream) = shared.lock() {
                    stream.stop();
                }
                // No reads from the shared file description can race this
                // handoff. Passive status must drain again before reporting.
                self.reports = Reports::default();
            }
        }

        fn activity_test(&mut self, until: Instant) -> Option<(OdinGyroStatus, Instant)> {
            let now = Instant::now();
            if now >= until {
                return None;
            }
            // The worker separately checks user demand on every wake.
            let deadline = (self.proven + LEASE).min(now + GYRO_REPORT_MAX_AGE);
            if let Some(shared) = &self.stream {
                let mut current = shared.lock().ok()?;
                if !current.active(Instant::now()) {
                    return None;
                }
                current.deadline = deadline;
                let (value, at) = current.status;
                return Some((value, (at + GYRO_REPORT_MAX_AGE).min(deadline)));
            }
            let file = self.file.try_clone().ok()?;
            let raw = self.raw.clone();
            let shared = Arc::new(Mutex::new(Stream {
                generation: self.generation,
                deadline,
                has_gravity: self.has_gravity,
                events: HostEvents::default(),
                status: (OdinGyroStatus::Waiting, now),
                stopped: false,
            }));
            let worker = shared.clone();
            std::thread::Builder::new()
                .name("odin-gyro-events".into())
                .spawn(move || {
                    run_events(file, &raw, &worker);
                    if let Ok(mut state) = worker.lock() {
                        state.stop();
                    }
                })
                .ok()?;
            *STREAM.lock().ok()? = Some(Arc::downgrade(&shared));
            self.stream = Some(shared);
            Some((OdinGyroStatus::Waiting, deadline))
        }

        fn sample(&mut self, armed: bool, ui: bool) -> Option<(OdinGyroStatus, Instant)> {
            // New poll, including activity/passive/quiet, retires the last
            // same-report slot before doing anything with the existing reader.
            self.source.clear_game_report();
            if !self.current() {
                return None;
            }
            let request = *TEST_REQUEST.lock().ok()?;
            if let Some((generation, at)) = request
                && generation == self.generation
                && at.elapsed() < GYRO_REPORT_MAX_AGE
            {
                if armed {
                    super::game::pause();
                }
                self.lane = Default::default();
                return self.activity_test(at + GYRO_REPORT_MAX_AGE);
            }
            self.stop_test();
            if armed {
                let raw = &self.raw;
                let expires = self.proven + LEASE;
                // The relative path is unchanged. Only an already verified complete
                // physical topology may publish packets for an independent native reader.
                let native_source = self.identity.as_ref()
                    .filter(|identity| identity.raw == self.raw).map(|_| &self.source);
                let status = self.lane.poll(self.generation, self.has_gravity, &mut self.file, native_source, expires, || {
                    Instant::now() < expires && Self::readable(raw)
                })?;
                if status.is_some() || !ui {
                    // Never carry a passive sequence baseline across a game drain.
                    self.reports = Reports::default();
                    return Some(game_status_receipt(status, Instant::now(), expires));
                }
            } else {
                self.lane = Default::default();
            }
            let (value, at) = self.reports.drain(&mut self.file, Instant::now())?;
            // Bound the displayed receipt by both the sample age and the
            // original owner lease, including when the reader stalls.
            self.current()
                .then_some((value, (at + GYRO_REPORT_MAX_AGE).min(self.proven + LEASE)))
        }
    }

    impl Drop for Reader {
        fn drop(&mut self) {
            self.source.retire();
            // Drop revokes only this generation's identity immediately,
            // before the next normal tick can publish the replacement.
            retire_identity(self.generation);
            super::game::roster(None, false);
            self.stop_test();
        }
    }

    enum Proof {
        Absent,
        Failed,
        Verified(DeckHidraw, DeckTarget, bool,Option<Arc<VerifiedIdentity>>),
    }

    #[derive(Default)]
    pub(crate) struct Monitor {
        checked: Option<Instant>,
        pending: Option<mpsc::Receiver<Proof>>,
        identified: bool,
        armed: bool,
        reader: Option<Reader>,
    }

    impl Monitor {
        pub(crate) fn playing(&self) -> bool {
            self.armed
        }

        pub(crate) fn tick(&mut self, ui_on: bool, eligible: bool, enabled: bool) {
            let ui = ui_on
                && DEMAND
                    .lock()
                    .is_ok_and(|d| d.is_some_and(|t| t.elapsed() < Duration::from_millis(500)));
            let reader = self.reader.as_ref().filter(|_| enabled && eligible);
            self.armed = super::game::roster(
                reader.map(|r| r.generation),
                reader.is_some_and(|r| r.has_gravity),
            );
            if !enabled
                || (!ui && !self.armed)
                || std::env::var_os("AURORA_ODIN_SESSION").as_deref()
                    != Some(std::ffi::OsStr::new("1"))
            {
                self.reset();
                return;
            }
            if let Some(rx) = &self.pending {
                match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {}
                    result => {
                        self.pending = None;
                        self.reader = match (result, self.checked) {
                            (Ok(Proof::Verified(raw, target, has_gravity,identity)), Some(at))
                                if at.elapsed() < LEASE =>
                            {
                                self.identified = true;
                                if let Some(mut reader) = self.reader.take()
                                    && reader.raw == raw
                                    && reader.source.same_target(&target)
                                    && reader.has_gravity == has_gravity
                                    // Source hotplug, loss or replacement of
                                    // the stronger identity retires the old
                                    // reader generation instead of rebasing it.
                                    && reader.identity == identity
                                    && reader.current()
                                {
                                    reader.proven = at;
                                    Some(reader)
                                } else {
                                    self.armed = false;
                                    Reader::open(raw, target, at, has_gravity,identity)
                                }
                            }
                            (Ok(Proof::Absent), _) => {
                                self.identified = false;
                                self.armed = false;
                                None
                            }
                            _ => {
                                self.identified = true;
                                self.armed = false;
                                None
                            }
                        };
                    }
                }
            }
            if self.pending.is_none() && self.checked.is_none_or(|t| t.elapsed() >= RECHECK) {
                let started=Instant::now();
                self.checked = Some(started);
                let (tx, rx) = mpsc::channel();
                if std::thread::Builder::new()
                    .name("odin-gyro-proof".into())
                    .spawn(move || {
                        let proof = match initial_target() {
                            Some((target,witness)) => {
                                prove(target,witness,started).map_or(Proof::Failed, |(raw, target, has_gravity,identity)| {
                                    Proof::Verified(raw, target, has_gravity,identity)
                                })
                            }
                            None => Proof::Absent,
                        };
                        let _ = tx.send(proof);
                    })
                    .is_ok()
                {
                    self.pending = Some(rx);
                } else {
                    self.reader = None;
                    self.armed = false;
                }
            }
            let observation = self
                .reader
                .as_mut()
                .and_then(|reader| reader.sample(self.armed, ui));
            if observation.is_none() {
                self.reader = None;
                self.armed = false;
            }
            publish(
                observation
                    .map(|(value, expires)| {
                        (value, expires, self.reader.as_ref().map(|r| r.generation),
                            self.reader.as_ref().map(|r| r.source.clone()), Instant::now())
                    })
                    .or_else(|| {
                        self.identified.then(|| {
                            (
                                OdinGyroStatus::Unavailable,
                                Instant::now() + GYRO_REPORT_MAX_AGE,
                                None,
                                None,
                                Instant::now(),
                            )
                        })
                    }),
                self.reader.as_ref().and_then(|reader|
                    reader.identity.as_ref().map(|identity|(identity.clone(),reader.proven))),
            );
        }

        pub(crate) fn reset(&mut self) {
            if self.checked.is_none() {
                return;
            }
            self.identified = false;
            self.armed = false;
            self.reader = None;
            self.pending = None;
            self.checked = None;
            publish(None,None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OdinGyroStatus::*,
        evidence::{Reports, game_status_receipt, matched_sources},
    };
    use crate::pads::GYRO_REPORT_MAX_AGE;
    use std::time::{Duration, Instant};

    #[test]
    fn w52_odin_game_gate_only_consumes_one_real_selected_channel() {
        super::game::motion::checks::check_gate();
    }

    #[test]
    fn w52_odin_game_relative_uses_actual_gate_units_and_new_scope_anchor() {
        super::game::motion::checks::check_relative();
    }

    #[test]
    fn w52_odin_game_no_gate_from_backlog_neutral_or_another_mode() {
        use crate::pads::gyro::{GyroActivation, GyroBehavior, GyroConfig};
        let config = GyroConfig {
            behavior: GyroBehavior::AsMouse,
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            ..Default::default()
        };
        let mut reports = Reports::default();
        let at = Instant::now();
        let packet = |seq, axes| {
            let mut p = frame(seq, axes);
            p[8] = 128;
            p
        };
        reports
            .drain(&mut Feed::one(packet(1, [1; 3])), at)
            .unwrap();
        reports
            .drain_game(&mut Feed::one(packet(2, [2; 3])), at, config)
            .unwrap();
        assert!(reports.game_trigger.unwrap().button_hold);
        reports
            .drain_game(&mut Feed::one(packet(3, [0; 3])), at, config)
            .unwrap();
        assert!(reports.game_trigger.is_none());
        let mut batch = Feed::one(packet(4, [4; 3]));
        batch.0.push_back(packet(5, [5; 3]));
        reports.drain_game(&mut batch, at, config).unwrap();
        assert!(reports.game_trigger.is_none());
        reports
            .drain(&mut Feed::one(packet(6, [6; 3])), at)
            .unwrap();
        assert!(reports.game_trigger.is_none());
    }

    fn frame(seq: u32, axes: [i16; 3]) -> [u8; 64] {
        let mut b = [0; 64];
        b[..4].copy_from_slice(&[1, 0, 9, 64]);
        b[4..8].copy_from_slice(&seq.to_le_bytes());
        for (i, v) in axes.iter().enumerate() {
            b[30 + 2 * i..32 + 2 * i].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    struct Trial {
        events: super::evidence::HostEvents,
        reports: Reports,
        now: Instant,
        seq: u32,
    }

    impl Trial {
        fn new() -> Self {
            let now = Instant::now();
            let mut reports = Reports::default();
            reports
                .drain(&mut Feed::one(frame(0, [1; 3])), now)
                .unwrap();
            reports
                .drain(&mut Feed::one(frame(1, [1; 3])), now)
                .unwrap();
            Self {
                events: Default::default(),
                reports,
                now,
                seq: 1,
            }
        }

        fn action(
            &mut self,
            action: super::OdinGyroCalibrationAction,
        ) -> super::OdinGyroCalibration {
            self.events.control(action, self.now)
        }

        fn next(&mut self, gyro: [i16; 3], gravity: [i16; 3], millis: u64) {
            self.now += Duration::from_millis(millis);
            self.seq += 1;
            let mut packet = frame(self.seq, gyro);
            for (index, axis) in gravity.into_iter().enumerate() {
                packet[24 + index * 2..26 + index * 2].copy_from_slice(&axis.to_le_bytes());
            }
            self.reports
                .drain_for_test(&mut Feed::one(packet), self.now, self.events.calibrating())
                .unwrap();
            assert!(self.events.observe(
                &mut self.reports,
                7,
                self.now,
                u64::from(self.seq),
                self.now
            ));
        }

        fn next_game(&mut self, bias: &mut super::game::GameBias,
            gyro: [i16; 3], gravity: [i16; 3], millis: u64,
        ) -> bool {
            use crate::pads::gyro::{GyroActivation, GyroBehavior, GyroConfig};
            self.now += Duration::from_millis(millis);
            self.seq += 1;
            let mut packet = frame(self.seq, gyro);
            for (index, axis) in gravity.into_iter().enumerate() {
                packet[24 + index * 2..26 + index * 2].copy_from_slice(&axis.to_le_bytes());
            }
            let config = GyroConfig { behavior: GyroBehavior::AsMouse,
                activation: GyroActivation::AlwaysOn, ..Default::default() };
            self.reports.drain_game_calibrating(
                &mut Feed::one(packet), self.now, config, bias.sampling(),
            ).unwrap();
            bias.reconcile(Some(77), self.now, false);
            bias.observe_reports(&mut self.events, &mut self.reports,
                7, self.now, u64::from(self.seq), self.now)
        }

        fn rest(&mut self, n: u32, ms: u64) {
            for _ in 0..n {
                let delta = if self.seq % 2 == 0 { 1 } else { -1 };
                self.next([3 + delta, 4, 5], [delta, 0, 16384], ms);
            }
        }
    }

    #[test]
    fn w52_odin_gyro_estimate_applies_only_to_this_test_and_cancels_safely() {
        use super::{OdinGyroCalibration::*, OdinGyroCalibrationAction::*};
        let mut t = Trial::new();
        t.rest(130, 16);
        assert_eq!(t.action(Inspect), Idle);
        assert_eq!(t.action(Start), Waiting);
        t.rest(120, 16);
        assert_eq!(
            t.action(Inspect),
            Sampling {
                collected: 119,
                target: 120
            }
        );
        t.rest(1, 16);
        let scale = 2000.0 / 32768.;
        let applied = Applied {
            offset_deg_s: [3. * scale, 5. * scale, -4. * scale],
        };
        assert_eq!(t.action(Inspect), applied);
        assert!(!t.events.calibrating());
        assert_eq!(t.action(Cancel), applied);
        t.next([3, 4, 5], [0; 3], 16);
        assert_eq!(t.events.take(7, t.now).unwrap().degrees_per_second, [0.; 3]);
        assert_eq!(t.action(Start), Waiting);
        t.rest(5, 16);
        assert_eq!(t.action(Cancel), applied);
        assert_eq!(t.action(Clear), Idle);
        assert!(t.events.take(7, t.now).is_none());
        t.next([3, 4, 5], [0; 3], 16);
        assert_eq!(
            t.events.take(7, t.now).unwrap().degrees_per_second,
            [3. * scale, 5. * scale, -4. * scale]
        );
    }

    #[test]
    fn w52_odin_game_bias_explicit_pending_expiry_and_scope_retirement() {
        use super::{OdinGyroCalibration::*, OdinGyroCalibrationAction::*, game::GameBias};
        let now = Instant::now();
        let mut bias = GameBias::default();
        assert_eq!(bias.control(Inspect, None, now), Idle);
        assert_eq!(bias.control(Start, None, now), Waiting);
        assert!(bias.estimate().is_none() && !bias.bias().calibrated);
        let late = now + Duration::from_secs(14);
        assert_eq!(bias.control(Start, None, late), Waiting);
        bias.reconcile(Some(77), now + Duration::from_secs(15), true);
        assert_eq!(bias.state(), Idle, "repeated Start did not extend old request");
        assert!(bias.estimate().is_none());

        let next = now + Duration::from_secs(16);
        assert_eq!(bias.control(Start, None, next), Waiting);
        bias.reconcile(None, next, true);
        assert!(bias.estimate().is_none());
        bias.reconcile(Some(77), next, true);
        assert!(bias.sampling() && bias.estimate().is_some());
        bias.reconcile(None, next, false);
        assert_eq!(bias.state(), Idle);
        bias.reconcile(Some(77), next, true);
        assert_eq!(bias.state(), Idle, "new foreground cannot silently rearm");
        bias.control(Start, Some(77), next);
        bias.reconcile(Some(77), next, true);
        bias.reconcile(Some(78), next, false);
        assert_eq!(bias.state(), Idle, "another target epoch retires the grant");
        bias.control(Start, None, next);
        assert_eq!(bias.control(Cancel, None, next), Idle);
        bias.control(Start, None, next);
        assert_eq!(bias.control(Clear, None, next), Idle);
        super::game::motion::checks::check_bias_scope();
    }

    #[test]
    fn w52_odin_game_bias_raw_stationary_only_and_never_borrows_activity_estimate() {
        use super::{OdinGyroCalibration::*, OdinGyroCalibrationAction::*, game::GameBias};
        let mut t = Trial::new();
        t.action(Start);
        t.rest(121, 16);
        assert!(matches!(t.action(Inspect), Applied { .. }));
        let scale = 2000.0 / 32768.;
        let expected = [3. * scale, 5. * scale, -4. * scale];

        let mut bias = GameBias::default();
        assert!(!bias.bias().calibrated);
        // Even with the synthetic activity HostEvents holding a completed
        // estimate, the actual game observation path returns uncorrected raw.
        assert!(t.next_game(&mut bias, [3, 4, 5], [0; 3], 16));
        assert_eq!(t.events.take(7, t.now).unwrap().degrees_per_second, expected);
        assert_eq!(bias.state(), Idle);

        assert_eq!(bias.control(Start, Some(77), t.now), Waiting);
        bias.reconcile(Some(77), t.now, true);
        // A constant or missing gravity witness cannot complete calibration.
        for _ in 0..8 {
            let delta = if t.seq % 2 == 0 { 1 } else { -1 };
            assert!(t.next_game(&mut bias, [3 + delta, 4, 5], [0, 0, 16384], 16));
        }
        assert!(!matches!(bias.state(), Applied { .. }));
        // Fresh legitimate motion interrupts; same stationary gate starts again.
        assert!(t.next_game(&mut bias, [90, 4, 5], [0, 0, 16384], 16));
        assert_eq!(bias.state(), Moving);
        for _ in 0..121 {
            let delta = if t.seq % 2 == 0 { 1 } else { -1 };
            assert!(t.next_game(&mut bias, [3 + delta, 4, 5], [delta, 0, 16384], 16));
        }
        assert_eq!(bias.state(), Applied { offset_deg_s: expected });
        assert!(bias.bias().calibrated);
        assert!(t.next_game(&mut bias, [3, 4, 5], [0; 3], 16));
        let raw = t.events.take(7, t.now).unwrap().degrees_per_second;
        assert_eq!(raw, expected);
        assert_eq!(bias.bias().apply(raw), [0.; 3], "correct only once on the game output path");
        // Same-source timeout invalidates applied readback; actual read of a
        // replacement generation or invalid host readiness also clears.
        let expired = t.now + GYRO_REPORT_MAX_AGE;
        bias.reconcile(Some(77), expired, false);
        assert_eq!(bias.state(), Idle);
        bias.control(Start, Some(77), expired);
        bias.reconcile(Some(77), expired, true);
        let replaced = expired + Duration::from_millis(1);
        assert!(!bias.observe_reports(&mut t.events, &mut t.reports, 8,
            replaced, u64::from(t.seq) + 1, replaced));
        assert_eq!(bias.state(), Idle);
        assert!(!bias.bias().calibrated);
    }

    #[test]
    fn w52_odin_gyro_estimate_rejects_stale_gravity_motion_and_transport_bursts() {
        use super::{OdinGyroCalibration::*, OdinGyroCalibrationAction::*};
        let mut t = Trial::new();
        t.action(Start);
        for i in 0..150 {
            t.next([i % 2 + 1, 4, 5], [0, 0, 16384], 16);
        }
        assert_eq!(t.action(Inspect), Waiting);
        t.next([2, 4, 5], [0; 3], 16);
        assert_eq!(t.action(Inspect), Waiting);
        t.rest(121, 1);
        assert!(matches!(
            t.action(Inspect),
            Sampling {
                collected: 1..=7,
                ..
            }
        ));
        t.next([4, 4, 5], [0, 16384, 0], 1);
        assert_eq!(t.action(Inspect), Moving);
        t.rest(12, 16);
        t.next([90, 4, 5], [0, 0, 16384], 1);
        assert_eq!(t.action(Inspect), Moving);
        t.rest(10, 16);
        assert!(matches!(t.action(Inspect), Sampling { .. }));
        assert_eq!(
            t.events.control(Inspect, t.now + GYRO_REPORT_MAX_AGE),
            Waiting
        );
        assert_eq!(t.action(Cancel), Idle);
    }

    #[test]
    fn m27a_odin_game_repeated_transport_cannot_renew_bias_or_consume_motion() {
        use super::{OdinGyroCalibration::*, OdinGyroCalibrationAction::*, game::GameBias};
        let mut t = Trial::new();
        let mut bias = GameBias::default();
        assert_eq!(bias.control(Start, Some(77), t.now), Waiting);
        bias.reconcile(Some(77), t.now, true);
        for _ in 0..121 {
            let d = if t.seq % 2 == 0 { 1 } else { -1 };
            assert!(t.next_game(&mut bias, [3 + d, 4, 5], [d, 0, 16384], 16));
        }
        assert!(matches!(bias.state(), Applied { .. }));
        // The renewal check does not take the consumer's sole sample.
        assert!(t.events.current_sample(7, t.now).is_some());
        assert!(t.events.take(7, t.now).is_some());
        assert!(t.events.take(7, t.now).is_none());
        let held = if t.seq % 2 == 1 { [4, 4, 5] } else { [2, 4, 5] };
        for _ in 0..14 {
            assert!(t.next_game(&mut bias, held, [0; 3], 10));
            assert!(t.events.current_sample(7, t.now).is_none());
        }
        assert!(matches!(bias.state(), Applied { .. }));
        assert!(t.next_game(&mut bias, held, [0; 3], 10));
        assert_eq!(bias.state(), Idle, "transport repeats must not extend the last real sample");
        assert!(t.next_game(&mut bias, [9, 4, 5], [0; 3], 10));
        assert_eq!(bias.state(), Idle, "new motion is not a new calibration request");
        let scale = 2000. / 32768.;
        assert_eq!(t.events.take(7, t.now).unwrap().degrees_per_second,
            [9. * scale, 5. * scale, -4. * scale]);
        assert!(!bias.bias().calibrated);
    }

    #[test]
    fn m27a_odin_activity_repeated_transport_cannot_keep_an_interrupted_bias() {
        use super::{OdinGyroCalibration::*, OdinGyroCalibrationAction::*};
        for neutral in [false, true] {
            let mut t = Trial::new();
            t.action(Start);
            t.rest(121, 16);
            assert!(matches!(t.action(Inspect), Applied { .. }));
            // Hold the LAST raw gyro unchanged, advancing only the Deck sequence.
            let last = if t.seq % 2 == 1 { [4, 4, 5] } else { [2, 4, 5] };
            let held = if neutral { [0; 3] } else { last };
            for _ in 0..14 { t.next(held, [0; 3], 10); }
            assert!(matches!(t.action(Inspect), Applied { .. }));
            t.next(held, [0; 3], 10);
            assert_eq!(t.action(Inspect), Idle, "150 ms without new gyro data");
            t.next([9, 4, 5], [0; 3], 10);
            t.next([8, 4, 5], [0; 3], 10);
            let raw = t.events.take(7, t.now).unwrap();
            let scale = 2000. / 32768.;
            assert_eq!(raw.degrees_per_second, [8. * scale, 5. * scale, -4. * scale]);
        }
    }

    #[test]
    fn w52_odin_gyro_estimate_fails_closed_on_reader_replacement_or_invalid_time() {
        use super::{OdinGyroCalibration::*, OdinGyroCalibrationAction::*};
        for (generation, ns) in [(8, 500), (7, 0)] {
            let mut t = Trial::new();
            t.action(Start);
            t.rest(121, 16);
            assert!(matches!(t.action(Inspect), Applied { .. }));
            let next = t.now + Duration::from_millis(1);
            assert!(!t.events.observe(&mut t.reports, generation, next, ns, next));
            assert_eq!(t.action(Inspect), Idle);
            assert!(t.events.take(7, next).is_none());
        }
    }

    #[test]
    fn w52_odin_gyro_host_event_inverts_deck_protocol_and_is_single_use() {
        let at = Instant::now();
        let mut events = super::evidence::HostEvents::default();
        let mut reports = Reports::default();
        let mut baseline = Feed::one(frame(10, [1; 3]));
        reports.drain(&mut baseline, at).unwrap();
        reports
            .drain(&mut Feed::one(frame(11, [1; 3])), at)
            .unwrap();
        let ready = at + Duration::from_millis(2);
        reports
            .drain(&mut Feed::one(frame(12, [16384, i16::MIN, -8192])), ready)
            .unwrap();
        assert!(events.observe(&mut reports, 4, ready, 4321, ready));
        let sample = events.take(4, ready).unwrap();
        assert_eq!(sample.degrees_per_second, [1000., -500., 2000.]);
        assert_eq!((sample.host_event_ns, sample.received_at), (4321, ready));
        assert!(events.take(4, ready).is_none());
        let next = ready + Duration::from_millis(2);
        reports
            .drain(&mut Feed::one(frame(13, [16384, i16::MIN, -8192])), next)
            .unwrap();
        assert!(events.observe(&mut reports, 4, next, 4322, next));
        assert!(events.take(4, next).is_none(), "counter-only repeat");
    }

    struct Feed(std::collections::VecDeque<[u8; 64]>);
    impl Feed {
        fn one(bytes: [u8; 64]) -> Self {
            Self([bytes].into())
        }
    }
    impl std::io::Read for Feed {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let Some(bytes) = self.0.pop_front() else {
                return Err(std::io::ErrorKind::WouldBlock.into());
            };
            out[..64].copy_from_slice(&bytes);
            Ok(64)
        }
    }

    fn held_mouse() -> crate::pads::gyro::GyroConfig {
        use crate::pads::gyro::{GyroActivation, GyroBehavior, GyroConfig};
        GyroConfig {
            behavior: GyroBehavior::AsMouse,
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            ..Default::default()
        }
    }

    fn mouse_frame(seq: u32, axes: [i16; 3], held: bool) -> [u8; 64] {
        let mut bytes = frame(seq, axes);
        bytes[8] = if held { 128 } else { 0 };
        bytes
    }

    // Hand-built reports, not captured device input. Different left/pad
    // coordinates make an incorrect right-stick offset observable.
    fn same_report_packet(seq: u32, rate: [i16; 3], right: [i16; 2], held: bool) -> [u8; 64] {
        let mut bytes = mouse_frame(seq, rate, held);
        bytes[20..22].copy_from_slice(&12345i16.to_le_bytes());
        bytes[22..24].copy_from_slice(&(-23456i16).to_le_bytes());
        bytes[48..50].copy_from_slice(&3456i16.to_le_bytes());
        bytes[50..52].copy_from_slice(&(-4567i16).to_le_bytes());
        bytes[52..54].copy_from_slice(&right[0].to_le_bytes());
        bytes[54..56].copy_from_slice(&right[1].to_le_bytes());
        bytes
    }

    #[test]
    fn m25n_odin_changed_sample_gap_uses_readiness_not_consumer_spacing() {
        use super::evidence::HostEvents;
        use crate::pads::gyro::{AimStream, MotionClock, TimedRate};
        use crate::vpad::RelativeMotion;

        for gap in [19_u64, 20, 21] {
            for sign in [-1_i16, 1] {
                let start = Instant::now();
                let mut reports = Reports::default();
                let mut events = HostEvents::default();
                let config = held_mouse();
                let mut aim = AimStream::default();
                aim.configure(42, Some(config), Default::default());
                reports.drain(&mut Feed::one(frame(10, [1; 3])), start).unwrap();

                // +X is -roll in the default handheld landscape orientation.
                // The 3ms changed report is consumed at 10ms; identical 12ms
                // and 18ms packets only refresh the physical button state.
                let end = 3 + gap;
                let schedule = [
                    (1, 1, 800, true), (2, 2, 1200, true), (3, 10, 1600, true),
                    (12, 12, 1600, true), (18, 18, 1600, true),
                    (end, end, 1638, true), (end + 10, end + 10, 1650, true),
                    (end + 11, end + 11, 1640, false),
                    (end + 12, end + 12, 1630, true),
                    (end + 13, end + 13, 1640, true),
                    (end + 23, end + 23, 1650, true),
                    (end + 33, end + 33, 24, true), // 1.465 deg/s: inside the deadzone
                    (end + 43, end + 43, 25, true), // 1.526 deg/s: keep the sub-count
                ];
                let mut had_motion = false;
                let mut counts = Vec::new();
                for (i, (ready_ms, read_ms, roll, held)) in schedule.into_iter().enumerate() {
                    let ready = start + Duration::from_millis(ready_ms);
                    let now = start + Duration::from_millis(read_ms);
                    let packet = mouse_frame(11 + i as u32, [0, 0, -sign * roll], held);
                    reports.drain_game(&mut Feed::one(packet), ready, config).unwrap();
                    assert!(events.observe_game(&mut reports, 7, ready, 1 + ready_ms * 1_000_000, now, None));
                    let trigger = reports.game_trigger.take().unwrap();
                    let sample = events.take(7, now);
                    if i == 3 || i == 4 {
                        assert!(sample.is_none(), "forwarded controls are not fresh angular samples");
                    }
                    let admitted = aim.admit_scoped_live(true, had_motion, sample.is_some(), trigger);
                    had_motion |= sample.is_some();
                    let delta = if admitted {
                        aim.relative_batch(sample.into_iter().map(|p| TimedRate {
                            clock: MotionClock::OdinHost(p.generation),
                            ns: p.host_event_ns,
                            degrees_per_second: p.degrees_per_second,
                        }), trigger)
                    } else {
                        RelativeMotion::default()
                    };
                    assert_eq!(delta.dy, 0);
                    counts.push(delta.dx);
                }
                let d = i32::from(sign);
                let first = if gap < 20 { 2 * d } else { 0 };
                assert_eq!(counts, [0, 0, 0, 0, 0, first, d, 0, 0, 0, d, 0, 0],
                    "gap={gap}ms sign={sign}");
            }
        }
    }

    #[test]
    fn m48x_odin_signed_subcounts_do_not_cross_a_control_only_release_route_or_gap() {
        use crate::pads::gyro::{AimStream, GyroActivation, GyroBehavior, GyroConfig, MotionClock, TimedRate};

        #[derive(Clone, Copy, Debug)]
        enum Boundary { Button, Output, Gap }
        for activation in [GyroActivation::ButtonHold, GyroActivation::ButtonNotHeld] {
            for sign in [-1_i16, 1] {
                for boundary in [Boundary::Button, Boundary::Output, Boundary::Gap] {
                    let cfg = GyroConfig {
                        activation, sensitivity: 1., mouse_counts_per_deg: 1.,
                        deadzone_deg_s: 0., ..held_mouse()
                    };
                    let active = activation == GyroActivation::ButtonHold;
                    let start = Instant::now();
                    let mut reports = Reports::default();
                    let mut events = super::evidence::HostEvents::default();
                    let mut aim = AimStream::default();
                    // The initial queue is discarded; the next packet anchors transport.
                    for seq in 0..=1 {
                        reports.drain(&mut Feed::one(frame(seq, [1; 3])), start).unwrap();
                    }
                    let mut seq = 1;
                    let mut step = |ms, tag: i16, pressed, config: GyroConfig| {
                        seq += 1;
                        let at = start + Duration::from_millis(ms);
                        // Changing only wire yaw provides fresh IMU evidence, not extra
                        // landscape motion. Pitch and roll yield opposite signed screen axes.
                        let raw = [1024 * sign, i16::MIN + tag, -1024 * sign];
                        let p = mouse_frame(seq, raw, pressed);
                        aim.configure(42, Some(config), Default::default());
                        reports.drain_game(&mut Feed::one(p), at, config).unwrap();
                        assert!(events.observe_game(&mut reports, 7, at, ms * 1_000_000, at, None));
                        let sample = events.take(7, at);
                        let fresh = sample.is_some();
                        let Some(gate) = reports.game_trigger.take() else {
                            aim.retire_live();
                            return (None, fresh, (0, 0));
                        };
                        let delta = if aim.admit_scoped_live(true, true, fresh, gate) {
                            aim.relative_batch(sample.into_iter().map(|s| TimedRate {
                                clock: MotionClock::OdinHost(s.generation), ns: s.host_event_ns,
                                degrees_per_second: s.degrees_per_second,
                            }), gate)
                        } else { Default::default() };
                        (Some(config.activation_active(gate)), fresh, (delta.dx, delta.dy))
                    };
                    let zero = (Some(true), true, (0, 0));
                    let one = (Some(true), true, (i32::from(sign), -i32::from(sign)));
                    assert_eq!(step(1, 1, active, cfg), zero); // activation edge
                    assert_eq!(step(2, 2, active, cfg), zero); // time anchor
                    assert_eq!(step(18, 3, active, cfg), one); // 62.5 deg/s * 16ms
                    assert_eq!(step(24, 4, active, cfg), zero); // leave ±0.375 counts

                    // Only the transport counter/control changes on this packet.
                    let (ms, control, pressed, dest) = match boundary {
                        Boundary::Button => (25, Some(false), !active, cfg),
                        Boundary::Output => (25, None, active, GyroConfig {
                            behavior: GyroBehavior::AsRightStick, ..cfg
                        }),
                        Boundary::Gap => (44, None, active, cfg), // exclusive 20ms cutoff
                    };
                    assert_eq!(step(ms, 4, pressed, dest), (control, false, (0, 0)));
                    assert_eq!(step(ms + 1, 5, active, cfg), zero);
                    assert_eq!(step(ms + 2, 6, active, cfg), zero);
                    // If the old fraction leaked, the first 6ms would already emit
                    // one count. The second must emit it, proving motion resumed.
                    assert_eq!(step(ms + 8, 7, active, cfg), zero, "{activation:?} {boundary:?}");
                    assert_eq!(step(ms + 14, 8, active, cfg), one);
                }
            }
        }
    }

    #[test]
    fn m49s_odin_mode_switch_respects_wire_deadzone_and_drops_mouse_fraction() {
        use super::evidence::HostEvents;
        use crate::pads::gyro::{
            AimStream, GyroBehavior, GyroConfig, GyroOrientation, GyroOutput, MotionClock,
            TimedRate,
        };

        // Exact wire units: 512 LSB * (2000/32768) = 31.25 deg/s.
        // Changing wire yaw makes the source fresh without changing the
        // landscape aim plane. Cross both signed first-LSB boundaries.
        let mouse = GyroConfig {
            sensitivity: 1.0,
            mouse_counts_per_deg: 1.0,
            deadzone_deg_s: 31.25,
            orientation: GyroOrientation::HandheldLandscape,
            ..held_mouse()
        };
        let stick = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            stick_full_scale_deg_s: 100.0,
            ..mouse
        };
        for sign in [-1_i16, 1] {
            let t0 = Instant::now();
            let at = |ms| t0 + Duration::from_millis(ms);
            let mut reports = Reports::default();
            let mut events = HostEvents::default();
            let mut aim = AimStream::default();
            for seq in 0..=1 {
                reports
                    .drain(&mut Feed::one(frame(seq, [0, 1, -sign * 1024])), at(seq as u64))
                    .unwrap();
            }
            let mut sequence = 1_u32;
            let mut step = |cfg: GyroConfig, ms: u64, roll: i16, right, placeholder| {
                sequence += 1;
                let rate = if placeholder {
                    [0; 3]
                } else {
                    [0, sequence as i16, -sign * roll]
                };
                let packet = same_report_packet(sequence, rate, right, true);
                // The reader's selected physical gate belongs to the actual
                // relative endpoint, not to a fabricated stick-mode reader.
                let now = at(ms);
                reports.drain_game(&mut Feed::one(packet), now, mouse).unwrap();
                assert!(events.observe_game(
                    &mut reports, 7, now, ms * 1_000_000, now, None,
                ));
                let motion = events.take(7, now);
                let same_report = events.take_same_report(7, now);
                assert!(events.take(7, now).is_none());
                assert!(events.take_same_report(7, now).is_none());
                let changed = aim.configure(42, Some(cfg), Default::default());
                let trigger = reports.game_trigger.take();
                if let (Some(motion), Some(packet)) = (motion, same_report) {
                    assert_eq!(packet.fields.raw_degrees_per_second, motion.degrees_per_second);
                    assert_eq!(packet.host_event_ns, motion.host_event_ns);
                    assert_eq!(packet.fields.transport_sequence, sequence);
                    assert!(packet.fields.motion_changed);
                }
                let mut dx = 0;
                let mut axes = None;
                if let Some(trigger) = trigger {
                    if cfg.behavior == GyroBehavior::AsMouse {
                        assert!(aim.gamepad(motion.map(|m| m.degrees_per_second), trigger).is_none());
                        if aim.admit_scoped_live(true, !changed, motion.is_some(), trigger) {
                            let delta = aim.relative_batch(motion.into_iter().map(|m| TimedRate {
                                clock: MotionClock::OdinHost(m.generation),
                                ns: m.host_event_ns,
                                degrees_per_second: m.degrees_per_second,
                            }), trigger);
                            assert_eq!(delta.dy, 0);
                            dx = delta.dx;
                        }
                    } else {
                        // No native projection without the exact checked
                        // current packet. The real consumer's additional
                        // foreground/calibration/physical fences remain out of scope.
                        let eligible = same_report.filter(|packet| packet.fields.motion_changed);
                        if aim.admit_scoped_live(eligible.is_some(), !changed, eligible.is_some(), trigger) {
                            let output = aim.gamepad(
                                eligible.map(|packet| packet.fields.raw_degrees_per_second), trigger,
                            );
                            let Some(GyroOutput::RightStick { x, y }) = output else {
                                panic!("fresh validated stick projection expected: {output:?}");
                            };
                            assert_eq!(y, 0.0);
                            axes = Some(x);
                        }
                    }
                } else {
                    aim.retire_live();
                }
                (dx, axes, motion.is_some(), same_report.is_some())
            };
            let centered = [0; 2];
            assert_eq!(step(mouse, 2, 1024, centered, false), (0, None, true, true)); // activation
            assert_eq!(step(mouse, 3, 1024, centered, false), (0, None, true, true)); // time anchor
            assert_eq!(step(mouse, 15, 1024, centered, false), (0, None, true, true)); // ±0.375
            assert_eq!(step(stick, 16, 513, centered, false), (0, None, true, true)); // old scope may not emit
            assert_eq!(step(stick, 17, 511, centered, false), (0, Some(0.0), true, true));
            assert_eq!(step(stick, 18, 512, centered, false), (0, Some(0.0), true, true));
            let first_lsb = f32::from(sign) * ((2000.0_f32 / 32768.0) / 100.0);
            let (dx, x, changed, stamped) = step(stick, 19, 513, centered, false);
            assert_eq!((dx, changed, stamped), (0, true, true));
            assert!((x.unwrap() - first_lsb).abs() < 1e-9, "wrong signed one-LSB deflection: {x:?}");

            // Invalid native right axes must not become a centered analog
            // receipt, even though a valid independent IMU event exists.
            assert_eq!(step(stick, 20, 513, [i16::MIN, 0], false), (0, None, true, false));
            assert_eq!(step(stick, 21, 513, centered, false), (0, None, true, true));
            let (_, recovered, _, _) = step(stick, 22, 513, centered, false);
            assert!((recovered.unwrap() - first_lsb).abs() < 1e-9);

            assert_eq!(step(mouse, 23, 1024, centered, false), (0, None, true, true));
            assert_eq!(step(mouse, 24, 1024, centered, false), (0, None, true, true));
            let first = step(mouse, 36, 1024, centered, false);
            assert_eq!(first, (0, None, true, true), "route switch carried an old fraction: sign={sign}");
            assert_eq!(step(mouse, 48, 1024, centered, false), (i32::from(sign), None, true, true));

            // Accumulate a new fractional count, then the real all-zero
            // placeholder invalidates both motion and the physical gate.
            assert_eq!(step(mouse, 60, 1024, centered, false), (0, None, true, true));
            assert_eq!(step(mouse, 68, 1024, centered, false), (0, None, true, true)); // +/−0.375
            assert_eq!(step(mouse, 69, 0, centered, true), (0, None, false, false));
            assert_eq!(step(mouse, 70, 1024, centered, false), (0, None, false, false));
            assert_eq!(step(mouse, 71, 1024, centered, false), (0, None, true, true));
            assert_eq!(step(mouse, 72, 1024, centered, false), (0, None, true, true));
            assert_eq!(step(mouse, 84, 1024, centered, false), (0, None, true, true),
                       "zero wire placeholder carried an old fraction: sign={sign}");
            assert_eq!(step(mouse, 96, 1024, centered, false), (i32::from(sign), None, true, true));
        }
    }

    #[test]
    fn w52_odin_same_report_exact_right_axes_prebias_gate_and_wrap() {
        use super::evidence::HostEvents;
        let start = Instant::now();
        let mut reports = Reports::default();
        let mut events = HostEvents::default();
        let config = held_mouse();
        reports.drain(&mut Feed::one(frame(u32::MAX - 2, [1; 3])), start).unwrap();
        let anchor = start + Duration::from_millis(1);
        reports.drain_game(&mut Feed::one(same_report_packet(u32::MAX-1,[1;3],[111,222],true)),
            anchor, config).unwrap();
        assert!(events.observe_game(&mut reports, 7, anchor, 100, anchor, None));
        assert!(events.take_same_report(7, anchor).is_none()); // pre-baseline, never input
        let ready = anchor + Duration::from_millis(1);
        let gyro = [-32768, -16384, 8192];
        reports.drain_game(&mut Feed::one(same_report_packet(u32::MAX,gyro,[32767,-32767],true)),
            ready, config).unwrap();
        assert!(events.observe_game(&mut reports, 7, ready, 200, ready, None));
        let exact = events.take_same_report(7, ready).unwrap();
        assert_eq!((exact.fields.transport_sequence, exact.delivery_sequence,
            exact.generation, exact.host_event_ns, exact.received_at), (u32::MAX,1,7,200,ready));
        assert_eq!(exact.fields.right,[32767,-32767]); // signed raw +up; no second Y flip
        assert_eq!(exact.fields.raw_degrees_per_second,[-2000.,500.,1000.]);
        assert!(exact.fields.motion_changed && exact.fields.trigger.button_hold);
        assert_eq!(events.take(7,ready).unwrap().degrees_per_second,exact.fields.raw_degrees_per_second);
        assert!(events.take_same_report(7,ready).is_none()); // one delivery

        let wrap = ready + Duration::from_millis(1);
        reports.drain_game(&mut Feed::one(same_report_packet(0,gyro,[-3,7],false)),wrap,config).unwrap();
        assert!(events.observe_game(&mut reports,7,wrap,300,wrap,None));
        let exact = events.take_same_report(7,wrap).unwrap();
        assert_eq!((exact.fields.transport_sequence,exact.delivery_sequence),(0,2));
        assert_eq!(exact.fields.right,[-3,7],"drift must not be silently reported as centered");
        assert!(!exact.fields.trigger.button_hold && !exact.fields.motion_changed);
        assert_eq!(exact.fields.raw_degrees_per_second,[-2000.,500.,1000.]);
        assert!(events.take(7,wrap).is_none(),"existing relative path receives no repeated motion");
    }

    #[test]
    fn w52_odin_same_report_selected_trigger_and_invalid_axis_do_not_borrow_other_input() {
        use crate::pads::gyro::GyroActivation;
        let mut trial = Trial::new();
        for (i, activation) in [GyroActivation::LeftTriggerPull,GyroActivation::RightTriggerPull].into_iter().enumerate() {
            let config = crate::pads::gyro::GyroConfig { activation, trigger_threshold: 0.5, ..held_mouse() };
            trial.now += Duration::from_millis(1); trial.seq += 1;
            let mut packet = same_report_packet(trial.seq,[2+i as i16;3],[0,32767],false);
            let (selected,other) = if i==0 {(44,46)}else{(46,44)};
            packet[selected..selected+2].copy_from_slice(&16384u16.to_le_bytes());
            packet[other..other+2].copy_from_slice(&65535u16.to_le_bytes()); // unselected channel ignored
            trial.reports.drain_game(&mut Feed::one(packet),trial.now,config).unwrap();
            assert!(trial.events.observe_game(&mut trial.reports,7,trial.now,u64::from(trial.seq),trial.now,None));
            let report=trial.events.take_same_report(7,trial.now).unwrap();
            assert_eq!(report.fields.right,[0,32767]);
            assert_eq!((report.fields.trigger.left_trigger,report.fields.trigger.right_trigger),
                if i==0 {(1.,0.)}else{(0.,1.)});
        }
        // IP v0.83.0's declared physical axis range is symmetric ±32767.
        // Malformed target right field rejects this source only; existing
        // relative motion/gate is unaffected.
        trial.now += Duration::from_millis(1); trial.seq += 1;
        trial.reports.drain_game(&mut Feed::one(same_report_packet(trial.seq,[8;3],[i16::MIN,0],true)),
            trial.now,held_mouse()).unwrap();
        assert!(trial.events.observe_game(&mut trial.reports,7,trial.now,u64::from(trial.seq),trial.now,None));
        assert!(trial.events.take_same_report(7,trial.now).is_none());
        assert!(trial.events.take(7,trial.now).is_some());
    }

    #[test]
    fn w52_odin_same_report_rejects_empty_backlog_truncation_zero_reset_time_and_calibration() {
        for case in 0..11 {
            let mut trial=Trial::new();
            trial.now += Duration::from_millis(1); trial.seq+=1;
            let packet=same_report_packet(trial.seq,[2;3],[12,-17],true);
            trial.reports.drain_game(&mut Feed::one(packet),trial.now,held_mouse()).unwrap();
            assert!(trial.events.observe_game(&mut trial.reports,7,trial.now,u64::from(trial.seq),trial.now,None));
            assert!(trial.events.take_same_report(7,trial.now).is_some());
            trial.now+=Duration::from_millis(1); trial.seq+=1;
            let now=trial.now;
            let next=same_report_packet(trial.seq,[3;3],[0,0],true);
            // Same actual poll preflight discards its previous slot before
            // reading, regardless of success/error or operation mode.
            trial.events.discard_same_report();
            match case {
                0 => { // empty read and fresh time are NOT a packet
                    trial.reports.drain_game(&mut Feed(Default::default()),now,held_mouse()).unwrap();
                    assert!(trial.events.observe_game(&mut trial.reports,7,now,u64::from(trial.seq),now,None));
                }
                1 => { // backlog: no one readiness stamp for multiple packets
                    let mut feed=Feed::one(next);
                    feed.0.push_back(same_report_packet(trial.seq+1,[4;3],[1,2],true));
                    trial.reports.drain_game(&mut feed,now,held_mouse()).unwrap();
                    assert!(trial.events.observe_game(&mut trial.reports,7,now,u64::from(trial.seq),now,None));
                }
                2 => { // truncated single report never admitted
                    let mut feed=std::io::Cursor::new(&next[..63]);
                    assert!(trial.reports.drain_game(&mut feed,now,held_mouse()).is_none());
                }
                3 => { // malformed header
                    let mut packet=next;packet[2]=8;
                    assert!(trial.reports.drain_game(&mut Feed::one(packet),now,held_mouse()).is_none());
                }
                4 => { // seq reset/discontinuity
                    assert!(trial.reports.drain_game(&mut Feed::one(same_report_packet(0,[3;3],[0,0],true)),now,held_mouse()).is_none());
                }
                5 => { // all-zero gyro placeholder cannot prove live IMU
                    trial.reports.drain_game(&mut Feed::one(same_report_packet(trial.seq,[0;3],[0,0],true)),now,held_mouse()).unwrap();
                    assert!(trial.events.observe_game(&mut trial.reports,7,now,u64::from(trial.seq),now,None));
                }
                6 => { // sample at exact host timeout, no source retained
                    trial.reports.drain_game(&mut Feed::one(next),now,held_mouse()).unwrap();
                    assert!(trial.events.observe_game(&mut trial.reports,7,now,u64::from(trial.seq),now+Duration::from_millis(20),None));
                }
                7 => { // replaced reader cannot adopt queued old packet
                    trial.reports.drain_game(&mut Feed::one(next),now,held_mouse()).unwrap();
                    assert!(!trial.events.observe_game(&mut trial.reports,8,now,u64::from(trial.seq),now,None));
                }
                8 => { // original packet expiry, no poll renewal
                    trial.reports.drain_game(&mut Feed::one(next),now,held_mouse()).unwrap();
                    assert!(trial.events.observe_game(&mut trial.reports,7,now,u64::from(trial.seq),now,None));
                    assert!(trial.events.take_same_report(7,now+Duration::from_millis(20)).is_none());
                }
                9 => { // during calibration do not hand input to game
                    trial.reports.drain_game_calibrating(&mut Feed::one(next),now,held_mouse(),true).unwrap();
                    assert!(trial.events.observe_game(&mut trial.reports,7,now,u64::from(trial.seq),now,None));
                }
                10 => { // passive/activity path has no game-source slot
                    trial.reports.drain(&mut Feed::one(next),now).unwrap();
                    assert!(trial.events.observe(&mut trial.reports,7,now,u64::from(trial.seq),now));
                }
                _=>unreachable!(),
            }
            assert!(trial.events.take_same_report(7,now).is_none(),"case {case}");
        }
    }

    #[test]
    fn w52_odin_game_pause_anchors_same_reader_without_motion_or_held_gate() {
        use super::evidence::HostEvents;
        let one_ms = Duration::from_millis(1);
        for quiet in [false, true] {
            for ms in [19, 20, 21, 149, 150, 151, 2_000] {
                let mut reports = Reports::default();
                let mut events = HostEvents::default();
                let start = Instant::now();
                reports.drain(&mut Feed::one(frame(10, [1; 3])), start).unwrap();
                let first = start + one_ms;
                reports.drain_game(
                    &mut Feed::one(mouse_frame(11, [5; 3], true)), first, held_mouse(),
                ).unwrap();
                assert!(events.observe_game(&mut reports, 7, first, 10, first, None));
                let last = first + one_ms;
                reports.drain_game(
                    &mut Feed::one(mouse_frame(12, [6; 3], true)), last, held_mouse(),
                ).unwrap();
                assert!(events.observe_game(&mut reports, 7, last, 11, last, None));
                assert!(events.take(7, last).is_some());

                let resumed = last + Duration::from_millis(ms);
                if quiet {
                    reports.quiet(resumed - one_ms);
                }
                reports.drain_game(
                    &mut Feed::one(mouse_frame(13, [200; 3], true)), resumed, held_mouse(),
                ).unwrap();
                assert!(events.observe_game(&mut reports, 7, resumed, 12, resumed, None));
                assert_eq!(reports.game_trigger.is_some_and(|t| t.button_hold), ms < 20);
                assert_eq!(events.take(7, resumed).is_some(), ms < 20);

                let next = resumed + one_ms;
                reports.drain_game(
                    &mut Feed::one(mouse_frame(14, [201; 3], false)), next, held_mouse(),
                ).unwrap();
                assert!(events.observe_game(&mut reports, 7, next, 13, next, None));
                assert!(!reports.game_trigger.unwrap().button_hold);
                assert_eq!(events.take(7, next).is_some(), quiet || ms < 150);

                // No re-arm or sign change: the caller sees the next actual
                // held gate and uncorrected Deck x/roll/-yaw convention.
                let fresh = next + one_ms;
                reports.drain_game(
                    &mut Feed::one(mouse_frame(15, [16384, i16::MIN, -8192], true)),
                    fresh, held_mouse(),
                ).unwrap();
                assert!(events.observe_game(&mut reports, 7, fresh, 14, fresh, None));
                assert!(reports.game_trigger.unwrap().button_hold);
                let sample = events.take(7, fresh).unwrap();
                assert_eq!(sample.degrees_per_second, [1000., -500., 2000.]);
                assert_eq!((sample.host_event_ns, sample.received_at), (14, fresh));
            }
        }
    }

    #[test]
    fn m46l_control_boundary_discards_mouse_and_analog_packets_but_retains_reader_order() {
        let start=Instant::now();
        let at=|ms| start+Duration::from_millis(ms);
        let mut reports=Reports::default();
        let mut events=super::evidence::HostEvents::default();
        let config=held_mouse();
        reports.drain(&mut Feed::one(frame(40,[1;3])),at(0)).unwrap();
        for (seq,ms,raw) in [(41,1,[2;3]),(42,2,[3;3])] {
            reports.drain_game(&mut Feed::one(mouse_frame(seq,raw,true)),at(ms),config).unwrap();
            assert!(events.observe_game(&mut reports,7,at(ms),ms*1_000_000,at(ms),None));
        }
        assert!(events.current_sample(7,at(2)).is_some());
        // Neither the last valid packet nor the held gate may escape a
        // same-reader control revision, even with the same numeric bias.
        events.discard_game_boundary(&mut reports);
        assert!(events.take(7,at(2)).is_none());
        assert!(events.take_same_report(7,at(2)).is_none());
        assert!(reports.game_trigger.is_none() && !reports.single_source());
        // Flush a pre-boundary packet in passive mode; its sequence still
        // participates in real transport validation, never output.
        reports.drain(&mut Feed::one(mouse_frame(43,[4;3],true)),at(3)).unwrap();
        events.discard_game_boundary(&mut reports);
        assert!(events.take(7,at(3)).is_none());
        assert!(events.take_same_report(7,at(3)).is_none());
        // Only a truly newer report can restart downstream motion.
        reports.drain_game(&mut Feed::one(mouse_frame(44,[5;3],true)),at(4),config).unwrap();
        assert!(events.observe_game(&mut reports,7,at(4),4_000_000,at(4),None));
        assert!(reports.game_trigger.unwrap().button_hold);
        assert!(events.take(7,at(4)).is_some());
        let fresh=events.take_same_report(7,at(4)).expect("fresh exact analog source packet");
        assert_eq!(fresh.fields.transport_sequence,44);
        assert!(events.take_same_report(7,at(4)).is_none());
        assert!(reports.drain_game(&mut Feed::one(mouse_frame(44,[6;3],true)),at(5),config).is_none(),
            "old transport sequence must not re-anchor after control revision");
    }

    #[test]
    fn w52_odin_game_issued_sample_expires_and_never_survives_a_new_packet() {
        use super::evidence::HostEvents;
        let one_ms = Duration::from_millis(1);
        for case in 0..6 {
            let mut reports = Reports::default();
            let mut events = HostEvents::default();
            let start = Instant::now();
            reports.drain(&mut Feed::one(frame(10, [1; 3])), start).unwrap();
            let first = start + one_ms;
            reports.drain_game(
                &mut Feed::one(mouse_frame(11, [5; 3], true)), first, held_mouse(),
            ).unwrap();
            assert!(events.observe_game(&mut reports, 7, first, 10, first, None));
            let ready = first + one_ms;
            reports.drain_game(
                &mut Feed::one(mouse_frame(12, [6; 3], true)), ready, held_mouse(),
            ).unwrap();
            assert!(events.observe_game(&mut reports, 7, ready, 11, ready, None));

            match case {
                0 => assert!(events.take(7, ready + Duration::from_millis(19)).is_some()),
                1 => assert!(events.take(7, ready + Duration::from_millis(20)).is_none()),
                2 => assert!(events.take(8, ready).is_none()),
                3 => assert!(events.take(7, ready - one_ms).is_none()),
                4 => {
                    let next = ready + one_ms;
                    reports.drain_game(
                        &mut Feed::one(mouse_frame(13, [6; 3], true)), next, held_mouse(),
                    ).unwrap();
                    assert!(events.observe_game(&mut reports, 7, next, 12, next, None));
                    assert!(events.take(7, next).is_none(), "identical packet cannot replay");
                }
                5 => {
                    let next = ready + one_ms;
                    reports.drain_game(
                        &mut Feed::one(mouse_frame(13, [7; 3], true)), next, held_mouse(),
                    ).unwrap();
                    assert!(events.observe_game(
                        &mut reports, 7, next, 12, next + Duration::from_millis(20), None,
                    ));
                    assert!(reports.game_trigger.is_none(), "late drain loses held gate");
                    assert!(!reports.single_source(), "late drain cannot renew calibration");
                }
                _ => unreachable!(),
            }
            assert!(events.take(7, ready + GYRO_REPORT_MAX_AGE).is_none());
        }
    }

    #[test]
    fn w52_odin_game_wrong_generation_bad_clock_and_slow_drain_cannot_reanchor() {
        use super::evidence::HostEvents;
        let one_ms = Duration::from_millis(1);
        for case in 0..6 {
            let mut reports = Reports::default();
            let mut events = HostEvents::default();
            let start = Instant::now();
            reports.drain(&mut Feed::one(frame(10, [1; 3])), start).unwrap();
            let first = start + one_ms;
            reports.drain_game(
                &mut Feed::one(mouse_frame(11, [5; 3], true)), first, held_mouse(),
            ).unwrap();
            assert!(events.observe_game(&mut reports, 7, first, 10, first, None));
            let next = first + one_ms;
            reports.drain_game(
                &mut Feed::one(mouse_frame(12, [6; 3], true)), next, held_mouse(),
            ).unwrap();
            let (generation, ready, ns, drained) = match case {
                0 => (8, next, 11, next),
                1 => (7, next, 0, next),
                2 => (7, next, 10, next),
                3 => (7, first, 11, next),
                4 => (7, next, 11, first),
                5 => (7, next, 11, next + Duration::from_millis(21)),
                _ => unreachable!(),
            };
            assert!(!events.observe_game(&mut reports, generation, ready, ns, drained, None));
            assert!(reports.game_trigger.is_none());
            assert!(events.take(generation, next).is_none());
        }
    }

    #[test]
    fn w52_odin_gyro_host_time_rejects_invalid_batches_and_wrong_lease() {
        let at = Instant::now();
        for case in 0..10 {
            let mut events = super::evidence::HostEvents::default();
            let mut reports = Reports::default();
            reports.drain(&mut Feed::one(frame(8, [1; 3])), at).unwrap();
            reports.drain(&mut Feed::one(frame(9, [1; 3])), at).unwrap();
            let first = at + Duration::from_millis(1);
            assert!(events.observe(&mut reports, 7, first, 1234, first));
            let ready = match case {
                0 => first,
                1 => first + Duration::from_millis(21),
                9 => {
                    // Repeated empty polls cannot refresh the last real delivery.
                    let resumed = first + GYRO_REPORT_MAX_AGE;
                    reports.quiet(resumed - Duration::from_millis(1));
                    resumed
                }
                _ => first + Duration::from_millis(2),
            };
            let drained = if case == 2 {
                ready + Duration::from_millis(21)
            } else {
                ready
            };
            let ns = match case {
                3 => 0,
                4 => 1234,
                5 => 1233,
                _ => 1235,
            };
            let mut feed = Feed::one(frame(10, [2; 3]));
            if case == 6 {
                feed.0.push_back(frame(11, [3; 3]));
            }
            reports.drain(&mut feed, ready).unwrap();
            assert_eq!(
                events.observe(&mut reports, 7, ready, ns, drained),
                (6..=8).contains(&case)
            );
            let read = if case == 8 {
                ready + GYRO_REPORT_MAX_AGE
            } else {
                ready
            };
            assert!(events.take(if case == 7 { 8 } else { 7 }, read).is_none());
        }
    }

    #[test]
    fn w52_odin_gyro_initial_queue_stalls_and_failed_drains_never_qualify() {
        struct Feed(u32, std::io::ErrorKind);
        impl std::io::Read for Feed {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.0 == 0 {
                    return Err(self.1.into());
                }
                self.0 -= 1;
                out[..64].copy_from_slice(&frame(500 - self.0, [1, self.0 as i16, 0]));
                Ok(64)
            }
        }
        let batch = || Feed(2, std::io::ErrorKind::WouldBlock);
        let mut r = Reports::default();
        let now = Instant::now();
        assert_eq!(r.drain(&mut batch(), now).unwrap().0, Waiting);
        assert_eq!(r.drain(&mut batch(), now).unwrap().0, Reporting);
        let stalled = now + GYRO_REPORT_MAX_AGE;
        assert_eq!(r.drain(&mut batch(), stalled).unwrap().0, Waiting);
        assert!(
            r.drain(&mut Feed(0, std::io::ErrorKind::PermissionDenied), stalled)
                .is_none()
        );
        assert!(
            Reports::default()
                .drain(&mut Feed(128, std::io::ErrorKind::WouldBlock), now)
                .is_none()
        );
    }

    #[test]
    fn w52_odin_gyro_changes_require_axes_not_transport_or_controls() {
        let mut r = Reports::default();
        let now = Instant::now();
        let mut bytes = frame(1, [0; 3]);
        assert!(r.accept(&bytes, now));
        for i in 2..=8 {
            bytes = frame(i, [0; 3]);
            bytes[8..30].fill(i as u8);
            bytes[36..].fill(i as u8);
            assert!(r.accept(&bytes, now));
        }
        assert_eq!(r.status(now).0, Waiting);
        assert!(r.accept(&frame(9, [1, 0, 0]), now));
        assert!(r.accept(&frame(10, [1, 0, 0]), now));
        assert_eq!(r.status(now).0, Waiting);
        assert!(r.accept(&frame(11, [1, 0, -1]), now));
        assert_eq!(r.status(now).0, Reporting);
        let later = now + GYRO_REPORT_MAX_AGE - Duration::from_millis(1);
        assert!(r.accept(&frame(12, [1, 0, -1]), later));
        let unchanged = r.status(later);
        assert_eq!(unchanged, (Reporting, now));
        let expires = now + GYRO_REPORT_MAX_AGE;
        assert_eq!(
            game_status_receipt(Some(unchanged), later, expires + GYRO_REPORT_MAX_AGE),
            (Reporting, expires)
        );
        assert_eq!(r.status(expires).0, Waiting);
        assert!(r.accept(&frame(13, [0; 3]), later));
        assert_eq!(r.status(now + GYRO_REPORT_MAX_AGE).0, Waiting);
    }

    #[test]
    fn w52_odin_game_receipt_expires_at_sample_age_or_earlier_owner_lease() {
        use crate::pads::gyro::{GyroActivation, GyroBehavior, GyroConfig};

        let mut reports = Reports::default();
        let config = GyroConfig {
            behavior: GyroBehavior::AsMouse,
            activation: GyroActivation::AlwaysOn,
            ..Default::default()
        };
        let drain = |reports: &mut Reports, sequence, axes, now| {
            reports
                .drain_game(&mut Feed::one(frame(sequence, axes)), now, config)
                .unwrap()
        };
        let start = Instant::now();
        let step = Duration::from_millis(1);
        let at = start + step;
        assert_eq!(drain(&mut reports, 1, [1; 3], start), (Waiting, start));
        assert_eq!(drain(&mut reports, 2, [1; 3], at), (Waiting, at));
        let report = drain(&mut reports, 3, [2; 3], at + step);
        assert_eq!(report, (Reporting, at));

        let expires = at + GYRO_REPORT_MAX_AGE;
        let renewed_age = expires + GYRO_REPORT_MAX_AGE;
        let lease = renewed_age + GYRO_REPORT_MAX_AGE;
        let early_lease = at + Duration::from_millis(80);
        assert_eq!(
            game_status_receipt(Some(report), at + step, early_lease),
            (Reporting, early_lease)
        );
        // A cached observation returned to Reader at the lease boundary
        // cannot pass the published receipt's strict now < expires check.
        assert_eq!(
            game_status_receipt(Some(report), early_lease, early_lease),
            (Reporting, early_lease)
        );

        let just_before = expires - step;
        let stationary = drain(&mut reports, 4, [2; 3], just_before);
        assert_eq!(stationary, report); // t=149 ms: no newer observation.
        assert_eq!(
            game_status_receipt(Some(stationary), just_before, lease),
            (Reporting, expires)
        );
        assert_eq!(
            game_status_receipt(Some(stationary), expires, lease),
            (Reporting, expires)
        ); // A poll completing late cannot move the deadline.
        reports.quiet(expires);
        let quiet = reports.status(expires);
        assert_eq!(quiet, (Waiting, expires)); // t=150 ms: no live Reporting.
        assert_eq!(
            game_status_receipt(Some(quiet), expires, lease),
            (Waiting, renewed_age)
        );
        assert_eq!(
            game_status_receipt(None, expires, early_lease),
            (Waiting, early_lease)
        );

        // A distinct, consecutive packet legitimately recovers Reporting.
        let motion = drain(&mut reports, 5, [3; 3], expires + step);
        assert_eq!(motion, (Reporting, expires));
        assert_eq!(
            game_status_receipt(Some(motion), expires + step, lease),
            (Reporting, renewed_age)
        );
    }

    #[test]
    fn w52_odin_gyro_wrap_replay_gap_and_shape_fences() {
        let now = Instant::now();
        for bad in [0, 2, u32::MAX] {
            let mut r = Reports::default();
            assert!(r.accept(&frame(u32::MAX, [0, 1, 0]), now));
            assert!(r.accept(&frame(0, [0, -1, 0]), now));
            assert_eq!(r.status(now).0, Reporting);
            assert!(!r.accept(&frame(bad, [1; 3]), now));
            assert_eq!(r.status(now).0, Waiting);
            assert!(r.accept(&frame(1, [1; 3]), now));
            assert_eq!(r.status(now).0, Waiting);
        }
        let mut r = Reports::default();
        let mut bytes = frame(1, [1; 3]);
        assert!(!r.accept(&bytes[..63], now));
        assert!(!r.accept(&[0; 65], now));
        for index in 0..4 {
            bytes[index] ^= 1;
            assert!(!r.accept(&bytes, now));
            bytes[index] ^= 1;
        }
    }

    #[test]
    fn w52_odin_gyro_sources_reject_virtual_xbox_and_malformed_inventory() {
        let ok = r#"as 3 "/dev/input/event3" "/dev/fastrpc-adsp-secure" "/dev/input/event5""#;
        let matches = |s: &str| matched_sources(s, "/dev/input/event5", "/dev/input/event3");
        assert!(matches(ok));
        assert!(!matches(&ok.replace("event5", "event12")));
        assert!(!matches(&ok.replace("event3", "event5")));
        assert!(!matches(&ok.replace("adsp", "cdsp")));
        assert!(!matches(&ok.replace("as 3", "as 4")));
        assert!(!matches(&format!("{ok} unquoted")));
    }

    #[test]
    fn m29d_imu_timestamp_regression_retires_host_events_and_quiet_rejects_backdated_poll() {
        use super::{
            OdinGyroCalibration::*, OdinGyroCalibrationAction::*,
            evidence::{Estimate, HostEvents},
        };

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);

        // An un-drained Reports must never fabricate an initial drain on quiet().
        let mut fresh = Reports::default();
        fresh.quiet(at(1));
        fresh
            .drain_game(&mut Feed::one(same_report_packet(1, [5; 3], [0, 0], true)), at(2), held_mouse())
            .unwrap();
        assert!(fresh.game_trigger.is_none());
        assert!(!fresh.single_source());

        // Normal quiet clears per-packet flags, and backdated quiet resets the baseline.
        let mut reports = Reports::default();
        reports.drain(&mut Feed::one(frame(10, [1; 3])), at(1)).unwrap();
        reports
            .drain_game(&mut Feed::one(same_report_packet(11, [5; 3], [0, 0], true)), at(2), held_mouse())
            .unwrap();
        assert!(reports.single_source() && reports.game_trigger.is_some());
        reports.quiet(at(3));
        assert!(!reports.single_source() && reports.game_trigger.is_none());
        reports.quiet(at(2)); // regressed wait_started resets baseline
        reports
            .drain_game(&mut Feed::one(same_report_packet(12, [6; 3], [0, 0], true)), at(4), held_mouse())
            .unwrap();
        assert!(reports.game_trigger.is_none() && !reports.single_source());

        // Game timestamp regression permanently retires HostEvents, clears external
        // calibration state and per-packet reports, and refuses later recovery/replay.
        let mut reports = Reports::default();
        let mut events = HostEvents::default();
        let mut est = Estimate::default();
        est.begin_game(at(1));
        reports.drain(&mut Feed::one(frame(19, [1; 3])), at(1)).unwrap();
        reports.drain(&mut Feed::one(frame(20, [1; 3])), at(1)).unwrap();
        reports
            .drain_game(&mut Feed::one(same_report_packet(21, [5; 3], [0, 0], true)), at(2), held_mouse())
            .unwrap();
        assert!(events.observe_game(&mut reports, 7, at(2), 2_000_000, at(2), Some(&mut est)));
        assert_eq!(events.take_same_report(7, at(2)).unwrap().delivery_sequence, 1);

        reports
            .drain_game(&mut Feed::one(same_report_packet(22, [6; 3], [0, 0], true)), at(3), held_mouse())
            .unwrap();
        assert!(!events.observe_game(&mut reports, 7, at(3), 1_500_000, at(3), Some(&mut est)));
        assert!(!reports.single_source() && reports.game_trigger.is_none());
        assert_eq!(est.game_state(), Idle);
        assert!(events.take(7, at(3)).is_none());
        assert!(events.take_same_report(7, at(3)).is_none());

        // Subsequent calls on the same retired HostEvents cannot rebase on a
        // regressed or advancing timestamp or recycle delivery_sequence.
        for (seq, ms, ns) in [(23u32, 4u64, 1_800_000u64), (24, 5, 5_000_000)] {
            reports
                .drain_game(&mut Feed::one(same_report_packet(seq, [7 + seq as i16; 3], [0, 0], true)), at(ms), held_mouse())
                .unwrap();
            assert!(!events.observe_game(&mut reports, 7, at(ms), ns, at(ms), Some(&mut est)));
            assert!(reports.game_trigger.is_none());
            assert!(events.take(7, at(ms)).is_none());
            assert!(events.take_same_report(7, at(ms)).is_none());
        }

        // Activity-test timestamp regression clears Applied bias and prevents re-arming.
        let mut trial = Trial::new();
        assert_eq!(trial.action(Start), Waiting);
        trial.rest(121, 16);
        assert!(matches!(trial.action(Inspect), Applied { .. }));
        trial.now += Duration::from_millis(1);
        trial.seq += 1;
        trial
            .reports
            .drain_for_test(&mut Feed::one(frame(trial.seq, [9, 4, 5])), trial.now, false)
            .unwrap();
        assert!(!trial.events.observe(&mut trial.reports, 7, trial.now, 1, trial.now));
        assert_eq!(trial.action(Inspect), Idle);
        assert_eq!(trial.action(Start), Idle, "retired HostEvents cannot restart calibration");
        assert!(trial.events.take(7, trial.now).is_none());
    }

    #[test]
    fn m29d_imu_stream_resume_game_switch_neutral_reactivation_and_recenter() {
        use super::{
            OdinGyroCalibration::*, OdinGyroCalibrationAction::*,
            evidence::HostEvents, game::GameBias,
        };
        use crate::pads::gyro::{AimStream, GyroActivation, GyroBehavior, GyroConfig, MotionClock, TimedRate};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let cfg_a = GyroConfig {
            behavior: GyroBehavior::AsMouse,
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            deadzone_deg_s: 0.0,
            sensitivity: 1.0,
            mouse_counts_per_deg: 1.0,
            ..Default::default()
        };
        let cfg_b = GyroConfig { sensitivity: 2.0, ..cfg_a };

        let mut reports = Reports::default();
        let mut events = HostEvents::default();
        let mut bias = GameBias::default();
        let mut aim = AimStream::default();
        aim.configure(42, Some(cfg_a), Default::default());
        assert_eq!(bias.control(Start, Some(10), at(0)), Waiting);
        bias.reconcile(Some(10), at(0), true);
        reports.drain(&mut Feed::one(frame(0, [1; 3])), at(0)).unwrap();
        reports.drain(&mut Feed::one(frame(1, [1; 3])), at(0)).unwrap();

        let mut seq = 1u32;
        let mut had_scope = false;
        let step = |reports: &mut Reports,
                    events: &mut HostEvents,
                    aim: &mut AimStream,
                    seq: &mut u32,
                    had_scope: &mut bool,
                    ms: u64,
                    roll: i16,
                    held: bool,
                    cfg: GyroConfig,
                    quiet_before: bool|
         -> (i32, i32) {
            if quiet_before {
                reports.quiet(at(ms - 1));
            }
            *seq += 1;
            let packet = same_report_packet(*seq, [0, 0, -roll], [0, 0], held);
            reports.drain_game(&mut Feed::one(packet), at(ms), cfg).unwrap();
            assert!(events.observe_game(reports, 7, at(ms), ms * 1_000_000, at(ms), None));
            let trigger = reports.game_trigger.take();
            let sample = events.take(7, at(ms));
            let Some(trigger) = trigger else {
                aim.retire_live();
                *had_scope = false;
                return (0, 0);
            };
            let admitted = aim.admit_scoped_live(true, *had_scope, sample.is_some(), trigger);
            *had_scope = admitted || (trigger.button_hold && sample.is_some());
            if !admitted {
                return (0, 0);
            }
            let delta = aim.relative_batch(
                sample.into_iter().map(|s| TimedRate {
                    clock: MotionClock::OdinHost(s.generation),
                    ns: s.host_event_ns,
                    degrees_per_second: s.degrees_per_second,
                }),
                trigger,
            );
            (delta.dx, delta.dy)
        };

        // Cold start stays neutral through scope + timestamp anchors, then emits 10 counts / 10ms.
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 1, 16384, true, cfg_a, false), (0, 0));
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 2, 16385, true, cfg_a, false), (0, 0));
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 12, 16384, true, cfg_a, false), (10, 0));

        // Short pause (25ms >= HOST_REPORT_WINDOW) and long drop (200ms >= GYRO_REPORT_MAX_AGE)
        // must re-anchor neutrally without any first-frame jump on resume.
        for pause in [25u64, 200] {
            let base = if pause == 25 { 37 } else { 260 };
            assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, base, 16385, true, cfg_a, true), (0, 0), "pause {pause}ms resume packet");
            assert!(events.take_same_report(7, at(base)).is_none());
            assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, base + 1, 16384, true, cfg_a, false), (0, 0), "pause {pause}ms scope anchor");
            assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, base + 2, 16385, true, cfg_a, false), (0, 0), "pause {pause}ms time anchor");
            assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, base + 12, 16384, true, cfg_a, false), (10, 0), "pause {pause}ms steady resume");
        }

        // Deactivate and reactivate: mouse remains strictly neutral across release and re-press edge.
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 275, 16385, false, cfg_a, false), (0, 0));
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 276, 16384, true, cfg_a, false), (0, 0));
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 277, 16385, true, cfg_a, false), (0, 0));
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 287, 16384, true, cfg_a, false), (10, 0));

        // Game switch (app 42 -> app 99): retires prior game bias and re-anchors neutrally with Game B sensitivity.
        bias.reconcile(Some(11), at(290), false);
        assert_eq!(bias.state(), Idle);
        assert!(aim.configure(99, Some(cfg_b), bias.bias()));
        had_scope = false;
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 290, 16385, true, cfg_b, false), (0, 0));
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 291, 16384, true, cfg_b, false), (0, 0));
        assert_eq!(step(&mut reports, &mut events, &mut aim, &mut seq, &mut had_scope, 301, 16385, true, cfg_b, false), (20, 0));

        // Activity-test calibration & recenter: cancel preserves prior offset, new calibration
        // recenters to 0, backdated Inspect fails closed, and Clear restores raw rates.
        let mut trial = Trial::new();
        assert_eq!(trial.action(Start), Waiting);
        trial.rest(121, 16);
        let scale = 2000.0 / 32768.0;
        let offset_a = [3.0 * scale, 5.0 * scale, -4.0 * scale];
        assert_eq!(trial.action(Inspect), Applied { offset_deg_s: offset_a });
        trial.next([3, 4, 5], [0; 3], 16);
        assert_eq!(trial.events.take(7, trial.now).unwrap().degrees_per_second, [0.0; 3]);

        // Interrupted recalibration cancelled by user preserves offset_a.
        assert_eq!(trial.action(Start), Waiting);
        trial.rest(5, 16);
        assert!(matches!(trial.action(Inspect), Sampling { collected: 4, target: 120 }));
        trial.next([90, 4, 5], [0, 0, 16384], 16);
        assert_eq!(trial.action(Inspect), Moving);
        assert_eq!(trial.action(Cancel), Applied { offset_deg_s: offset_a });

        // Recenter onto a new resting offset B ([6, -2, 8]).
        assert_eq!(trial.action(Start), Waiting);
        for _ in 0..121 {
            let d = if trial.seq % 2 == 0 { 1 } else { -1 };
            trial.next([6 + d, -2, 8], [d, 0, 16384], 16);
        }
        let offset_b = [6.0 * scale, 8.0 * scale, 2.0 * scale];
        assert_eq!(trial.action(Inspect), Applied { offset_deg_s: offset_b });
        trial.next([6, -2, 8], [0; 3], 16);
        assert_eq!(trial.events.take(7, trial.now).unwrap().degrees_per_second, [0.0; 3]);

        // Backdated control timestamp fails closed on both in-progress sampling and prior bias.
        assert_eq!(trial.action(Start), Waiting);
        trial.rest(5, 16);
        assert!(matches!(trial.action(Inspect), Sampling { collected: 4, target: 120 }));
        let backdated = trial.now - Duration::from_millis(1);
        assert_eq!(trial.events.control(Inspect, backdated), Waiting);
        assert_eq!(trial.action(Cancel), Idle);
        assert_eq!(trial.action(Clear), Idle);
        trial.next([7, -2, 8], [0; 3], 16);
        assert_eq!(
            trial.events.take(7, trial.now).unwrap().degrees_per_second,
            [7.0 * scale, 8.0 * scale, 2.0 * scale]
        );
    }

    #[test]
    fn m53s_activity_exit_drains_held_backlog_and_reanchors_raw_game_motion() {
        use super::{OdinGyroCalibration::*, OdinGyroCalibrationAction::*, evidence::HostEvents,
            game::GameBias};
        use crate::pads::gyro::{AimStream, GyroConfig, MotionClock, TimedRate};
        for cancelled in [false, true] {
            let mut activity = Trial::new();
            assert_eq!(activity.action(Start), Waiting);
            activity.rest(121, 16);
            assert!(matches!(activity.action(Inspect), Applied { .. }));
            if cancelled {
                assert_eq!(activity.action(Start), Waiting);
                activity.rest(5, 16);
                assert!(matches!(activity.action(Cancel), Applied { .. }));
            }
            activity.next([3, 4, 5], [0; 3], 16);
            let end = activity.now;
            let stale = activity.events.current_sample(7, end).unwrap();
            assert_eq!(stale.degrees_per_second, [0.; 3]);
            // Reader::sample resets the game lane during activity; Lane::poll
            // performs an initial passive drain on return to the same reader.
            let mut reports = Reports::default();
            let mut events = HostEvents::default();
            let mut bias = GameBias::default();
            let mut aim = AimStream::default();
            let cfg = GyroConfig { deadzone_deg_s: 0., sensitivity: 1.,
                mouse_counts_per_deg: 1., ..held_mouse() };
            assert!(aim.configure(42, Some(cfg), bias.bias()));
            let at = |ms| end + Duration::from_millis(ms);
            let seq = activity.seq;
            let mut backlog = Feed::one(mouse_frame(seq, [0, 0, -16384], true));
            backlog.0.push_back(mouse_frame(seq + 1, [0, 0, -16385], true));
            reports.drain(&mut backlog, at(1)).unwrap();
            events.discard_game_boundary(&mut reports);
            assert!(events.take(7, at(1)).is_none());
            assert!(events.take_same_report(7, at(1)).is_none());
            assert!(reports.game_trigger.is_none());
            assert_eq!(bias.state(), Idle);
            assert!(!bias.bias().calibrated);

            let mut had_scope = false;
            let mut step = |seq, ms, roll: i16, held| {
                let now = at(ms);
                reports.drain_game(&mut Feed::one(mouse_frame(seq, [0, 0, -roll], held)), now, cfg).unwrap();
                assert!(bias.observe_reports(&mut events, &mut reports, 7, now, ms * 1_000_000, now));
                let sample = events.take(7, now);
                let report = events.take_same_report(7, now);
                assert!(events.take(7, now).is_none() && events.take_same_report(7, now).is_none());
                if let Some(ref sample) = sample {
                    assert_eq!((sample.generation, sample.received_at, sample.host_event_ns), (7, now, ms * 1_000_000));
                    assert_eq!(sample.degrees_per_second, [0., -f32::from(roll) * (2000. / 32768.), 0.]);
                }
                if let Some(report) = report {
                    assert_eq!(report.fields.transport_sequence, seq);
                    assert_eq!(report.fields.trigger.button_hold, held);
                }
                let Some(trigger) = reports.game_trigger.take() else {
                    aim.retire_live();
                    had_scope = false;
                    return (sample.is_some(), (0, 0));
                };
                let admitted = aim.admit_scoped_live(true, had_scope, sample.is_some(), trigger);
                had_scope = admitted || (trigger.button_hold && sample.is_some());
                let delta = if admitted {
                    aim.relative_batch(sample.into_iter().map(|s| TimedRate {
                        clock: MotionClock::OdinHost(s.generation), ns: s.host_event_ns,
                        degrees_per_second: s.degrees_per_second,
                    }), trigger)
                } else { Default::default() };
                (sample.is_some(), (delta.dx, delta.dy))
            };
            assert_eq!(step(seq + 2, 2, 16384, true), (false, (0, 0)));
            assert_eq!(step(seq + 3, 3, 16385, true), (true, (0, 0)));
            assert_eq!(step(seq + 4, 4, 16384, true), (true, (0, 0)));
            assert_eq!(step(seq + 5, 14, 16385, true), (true, (10, 0)));
            assert_eq!(step(seq + 6, 15, 16384, false), (true, (0, 0)));
            assert_eq!(step(seq + 7, 16, 16385, true), (true, (0, 0)));
            assert_eq!(step(seq + 8, 17, 16384, true), (true, (0, 0)));
            assert_eq!(step(seq + 9, 27, 16385, true), (true, (10, 0)));
            // Actual missing transport sequence retires the reader.
            assert!(reports.drain_game(&mut Feed::one(mouse_frame(seq + 11, [0, 0, -16384], true)),
                at(28), cfg).is_none());
            assert!(events.take(8, at(28)).is_none());
            let mut fresh_reports = Reports::default();
            let mut fresh_events = HostEvents::default();
            fresh_reports.drain(&mut Feed::one(mouse_frame(900, [0, 0, -16384], true)), at(30)).unwrap();
            fresh_events.discard_game_boundary(&mut fresh_reports);
            fresh_reports.drain_game(&mut Feed::one(mouse_frame(901, [0, 0, -16385], true)), at(31), cfg).unwrap();
            assert!(fresh_events.observe_game(&mut fresh_reports, 8, at(31), 31_000_000, at(31), None));
            assert!(fresh_events.take(8, at(31)).is_none());
            fresh_reports.drain_game(&mut Feed::one(mouse_frame(902, [0, 0, -16384], true)), at(32), cfg).unwrap();
            assert!(fresh_events.observe_game(&mut fresh_reports, 8, at(32), 32_000_000, at(32), None));
            assert!(fresh_events.current_sample(7, at(32)).is_none());
            assert_eq!(fresh_events.take(8, at(32)).unwrap().generation, 8);
            assert!(fresh_events.take(8, at(32)).is_none());
        }
    }
}
