//! Bounded, explicitly authorized local microphone check. No codec, network,
//! recording, call engine or persistent samples. The backend opens only the
//! exact live routes selected for this attempt; no default or auto-reopen.

use crate::audio::{Backend, DeviceRoute, OutputRetirement, PcmTime, Stream, System};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use std::time::Duration;

const SAMPLES: usize = 960;
const MAX_TEST: Duration = Duration::from_secs(12);
const VIEW_LEASE: Duration = Duration::from_millis(300);
const SAMPLE_AGE: Duration = Duration::from_millis(80);
const TICK: Duration = Duration::from_millis(20);
const MONITOR_GAIN: f32 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase { Starting, Running, Stopped, Unavailable }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readback {
    pub phase: Phase,
    pub level: Option<u8>,
    pub monitoring: bool,
    pub released: bool,
}

struct Pcm {
    stamp: PcmTime,
    samples: [f32; SAMPLES],
}

struct Data {
    began: PcmTime,
    heartbeat: PcmTime,
    phase: Phase,
    level: Option<(PcmTime, u8)>,
    frame: Option<Pcm>,
    input: Option<OutputRetirement>,
    output: Option<OutputRetirement>,
}

impl Data {
    fn current(&self, now: PcmTime) -> bool {
        !now.exceeds(self.began, MAX_TEST) && !now.exceeds(self.heartbeat, VIEW_LEASE)
            // Once input was measured, PCM continuity is part of this exact
            // gesture, even when no UI read occurred during a capture gap.
            && self.level.is_none_or(|(at, _)| !now.exceeds(at, SAMPLE_AGE))
    }
}

struct Gate {
    cancelled: AtomicBool,
    // Cancellation seals admission first. A different thread can finish
    // worker teardown while the winning canceller still retires handles.
    // Both proofs are required before a replacement may claim release.
    stop_complete: AtomicBool,
    done: AtomicBool,
    monitoring: bool,
    data: Mutex<Data>,
    #[cfg(test)]
    clock_fixture: Option<PcmTime>,
}

impl Gate {
    fn new(monitoring: bool, now: PcmTime) -> Self {
        Self {
            cancelled: AtomicBool::new(false), stop_complete: AtomicBool::new(false),
            done: AtomicBool::new(false), monitoring,
            #[cfg(test)]
            clock_fixture: None,
            data: Mutex::new(Data {
                began: now, heartbeat: now, phase: Phase::Starting, level: None, frame: None,
                input: None, output: None,
            }),
        }
    }

    fn now(&self) -> PcmTime {
        #[cfg(test)]
        if let Some(now) = self.clock_fixture { return now; }
        PcmTime::now()
    }

    #[cfg(test)]
    fn fixture(monitoring: bool, now: PcmTime) -> Self {
        Self { clock_fixture: Some(now), ..Self::new(monitoring, now) }
    }

    fn stop(&self, phase: Phase) {
        // First seal future callbacks/open admission. The short memory lock
        // contains no device work; exact-stream handles retire outside it.
        if self.cancelled.swap(true, Ordering::AcqRel) { return; }
        self.finish_stop(self.data.lock().unwrap_or_else(|p| p.into_inner()), phase);
    }

    fn stop_locked(&self, data: std::sync::MutexGuard<'_, Data>, phase: Phase) {
        // A callback already holding the short try_lock must not wait for
        // itself, the worker or a page repaint. Only the winner retires.
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.finish_stop(data, phase);
        }
    }

    fn finish_stop(&self, mut data: std::sync::MutexGuard<'_, Data>, phase: Phase) {
        data.phase = phase;
        data.frame = None;
        data.level = None;
        let (input, output) = (data.input.take(), data.output.take());
        drop(data);
        // Seal output first so an already-pulled sidetone frame cannot
        // enter another write while the capture handle is retiring.
        if let Some(output) = output { output.retire(); }
        if let Some(input) = input { input.retire(); }
        self.stop_complete.store(true, Ordering::Release);
    }

    fn released(&self) -> bool {
        self.done.load(Ordering::Acquire) && self.stop_complete.load(Ordering::Acquire)
    }

    fn current_at(&self, now: PcmTime) -> bool {
        !self.cancelled.load(Ordering::Acquire)
            && self.data.lock().is_ok_and(|d| d.current(now))
            && !self.cancelled.load(Ordering::Acquire)
    }

    fn check_at(&self, now: PcmTime) -> bool {
        let current = self.current_at(now);
        if !current { self.stop(Phase::Stopped); }
        current
    }

    fn keep_at(&self, now: PcmTime) -> bool {
        if self.cancelled.load(Ordering::Acquire) { return false; }
        let current = self.data.lock().is_ok_and(|mut d| {
            if !d.current(now) || now.monotonic < d.heartbeat.monotonic { return false; }
            d.heartbeat = now;
            true
        });
        if !current { self.stop(Phase::Stopped); }
        current && !self.cancelled.load(Ordering::Acquire)
    }

    fn attach(&self, handle: OutputRetirement, input: bool) -> bool {
        let Ok(mut data) = self.data.lock() else { handle.retire(); return false; };
        if self.cancelled.load(Ordering::Acquire) {
            drop(data);
            handle.retire();
            return false;
        }
        let slot = if input { &mut data.input } else { &mut data.output };
        if slot.is_some() {
            drop(data);
            handle.retire();
            return false;
        }
        *slot = Some(handle);
        true
    }

    fn ready(&self) -> bool {
        if !self.check_at(self.now()) { return false; }
        self.data.lock().is_ok_and(|mut data| {
            if self.cancelled.load(Ordering::Acquire) || data.input.is_none()
                || (self.monitoring && data.output.is_none()) {
                return false;
            }
            data.phase = Phase::Running;
            true
        })
    }

    fn capture_at(&self, samples: &[f32], now: PcmTime) {
        if self.cancelled.load(Ordering::Acquire) { return; }
        let Ok(mut data) = self.data.try_lock() else { return; };
        if data.phase != Phase::Running || self.cancelled.load(Ordering::Acquire) { return; }
        if !data.current(now) {
            self.stop_locked(data, Phase::Stopped);
            return;
        }
        // A delayed timestamp cannot overwrite a newer measurement or move
        // its expiry backwards. A malformed startup sample grants nothing.
        if data.level.is_some_and(|(at, _)| now.monotonic < at.monotonic) { return; }
        if samples.len() != SAMPLES || samples.iter().any(|v| !v.is_finite()) {
            if data.level.is_some() { self.stop_locked(data, Phase::Stopped); }
            return;
        }
        let peak = samples.iter().fold(0.0f32, |peak, &v| peak.max(v.abs().min(1.0)));
        data.level = Some((now, (peak * 100.0).round() as u8));
        if self.monitoring {
            let mut local = [0.0; SAMPLES];
            for (out, &value) in local.iter_mut().zip(samples) {
                *out = value.clamp(-1.0, 1.0) * MONITOR_GAIN;
            }
            // One transient frame at most, consumed once; no recording queue.
            data.frame = Some(Pcm { stamp: now, samples: local });
        }
    }

    fn pull_at(&self, output: &mut [f32], now: PcmTime) {
        output.fill(0.0);
        if self.cancelled.load(Ordering::Acquire) { return; }
        let Ok(mut data) = self.data.try_lock() else { return; };
        // Never replay a previously consumed or aged frame, including after a
        // clock discontinuity. Startup and retirement always stay silent.
        if data.phase != Phase::Running || self.cancelled.load(Ordering::Acquire) { return; }
        if !data.current(now) {
            self.stop_locked(data, Phase::Stopped);
            return;
        }
        let frame = data.frame.take();
        if output.len() != SAMPLES { return; }
        if let Some(frame) = frame.filter(|p| now.monotonic >= p.stamp.monotonic
            && !now.exceeds(p.stamp, SAMPLE_AGE)) {
            output.copy_from_slice(&frame.samples);
        }
        if self.cancelled.load(Ordering::Acquire) { output.fill(0.0); }
    }

    fn readback_with(&self, clock: impl FnOnce() -> PcmTime) -> Readback {
        let terminal = |phase| Readback {
            phase, level: None, monitoring: false, released: self.released(),
        };
        let data = match self.data.lock() {
            Ok(data) => data,
            Err(poison) => {
                self.stop_locked(poison.into_inner(), Phase::Unavailable);
                return terminal(Phase::Unavailable);
            }
        };
        // Sample inside the same snapshot. Sampling before locking could
        // make a newly arrived frame look future-dated and falsely report a
        // gap, causing the client to retire a perfectly continuous capture.
        let now = clock();
        if !self.cancelled.load(Ordering::Acquire) && !data.current(now) {
            self.stop_locked(data, Phase::Stopped);
            return terminal(Phase::Stopped);
        }
        let cancelled = self.cancelled.load(Ordering::Acquire);
        Readback {
            phase: if cancelled && matches!(data.phase, Phase::Starting | Phase::Running) {
                Phase::Stopped
            } else { data.phase },
            level: if cancelled || data.phase != Phase::Running { None } else {
                data.level.filter(|(at, _)| now.monotonic >= at.monotonic).map(|(_, level)| level)
            },
            monitoring: !cancelled && data.phase == Phase::Running && self.monitoring,
            released: self.released(),
        }
    }

    #[cfg(test)]
    fn readback(&self, now: PcmTime) -> Readback { self.readback_with(|| now) }
}

fn exact(route: &DeviceRoute, device: &str) -> bool {
    !device.is_empty() && device.len() <= 1024 && route.id == device
        && route.serial != 0 && route.instance != 0
}

struct Pair {
    gate: Arc<Gate>,
    input: Option<(Box<dyn Stream>, DeviceRoute)>,
    output: Option<(Box<dyn Stream>, DeviceRoute)>,
}

impl Pair {
    fn check_live(&self) -> bool {
        let live = self.input.as_ref().is_some_and(|(stream, route)| stream.failure().is_none()
            && stream.route().as_ref() == Some(route))
            && (!self.gate.monitoring || self.output.as_ref().is_some_and(|(stream, route)|
                stream.failure().is_none() && stream.route().as_ref() == Some(route)));
        if !live {
            self.gate.stop(Phase::Unavailable);
        }
        live
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        // Retire the pair before either potentially blocking stream Drop.
        self.gate.stop(Phase::Unavailable);
    }
}

fn open_pair(backend: &dyn Backend, gate: Arc<Gate>, input: &str, output: Option<&str>) -> Result<Pair, ()> {
    let mut pair = Pair { gate: gate.clone(), input: None, output: None };
    if !gate.check_at(gate.now()) { return Err(()); }
    let input_route = backend.resolve_input_candidate(Some(input), &gate.cancelled)
        .map_err(|_| ())?.filter(|r| exact(r, input)).ok_or(())?;
    let output_route = if let Some(output) = output {
        let route = backend.resolve_local_output(output, &gate.cancelled).map_err(|_| ())?;
        if !exact(&route, output) || route.instance != input_route.instance { return Err(()); }
        Some(route)
    } else { None };
    if !gate.check_at(gate.now()) { return Err(()); }
    let source = gate.clone();
    let stream = backend.open_input_candidate(Some(input), Some(&input_route),
        Box::new(move |pcm| source.capture_at(pcm, source.now())), &gate.cancelled).map_err(|_| ())?;
    pair.input = Some((stream, input_route));
    let (stream, route) = pair.input.as_ref().ok_or(())?;
    if stream.route().as_ref() != Some(route) || stream.failure().is_some()
        || !gate.attach(stream.local_input_retirement().ok_or(())?, true) {
        return Err(());
    }
    if let (Some(output), Some(route)) = (output, output_route) {
        if !gate.check_at(gate.now()) { return Err(()); }
        let sink = gate.clone();
        let stream = backend.open_local_output(output, &route,
            Box::new(move |pcm| sink.pull_at(pcm, sink.now())), &gate.cancelled).map_err(|_| ())?;
        pair.output = Some((stream, route));
        let (stream, route) = pair.output.as_ref().ok_or(())?;
        if !gate.attach(stream.output_retirement().ok_or(())?, false)
            || stream.confirm_output_route(&gate.cancelled).ok().as_ref() != Some(route) {
            return Err(());
        }
    }
    // Output confirmation can outlast the input proof. Keep PCM admission
    // sealed until the pair is still live after all startup work.
    if !pair.check_live() || !gate.ready() { return Err(()); }
    Ok(pair)
}

// Publish worker release even if a backend unexpectedly unwinds. Pair's
// drop retires streams before this guard, so no successor overlaps teardown.
struct WorkerDone(Arc<Gate>);
impl Drop for WorkerDone {
    fn drop(&mut self) {
        self.0.stop(Phase::Unavailable);
        self.0.done.store(true, Ordering::Release);
    }
}

/// Sole client-owned handle. Dropping/revoking synchronously seals both PCM
/// admissions, then the bounded worker releases/reaps the actual streams.
pub struct Monitor {
    gate: Arc<Gate>,
}

impl Monitor {
    pub fn supported() -> bool { cfg!(target_os = "linux") }

    /// The client must provide current explicit per-visit consent and a
    /// concrete already-selected endpoint. This never grants call capture.
    pub fn start(input: String, output: Option<String>) -> Result<Self, ()> {
        if !Self::supported() || input.is_empty() || input.len() > 1024
            || output.as_ref().is_some_and(|id| id.is_empty() || id.len() > 1024) {
            return Err(());
        }
        let gate = Arc::new(Gate::new(output.is_some(), PcmTime::now()));
        // Watch independently of a stalled route/open operation; never
        // rearm after elapsed view, absolute deadline or suspend.
        let watch = gate.clone();
        std::thread::Builder::new().name("local-mic-test-watch".into()).spawn(move || {
            while watch.check_at(PcmTime::now()) {
                std::thread::sleep(TICK);
            }
        }).map_err(|_| ())?;
        let worker = gate.clone();
        if std::thread::Builder::new().name("local-mic-test".into()).spawn(move || {
            let _done = WorkerDone(worker.clone());
            if let Ok(pair) = open_pair(&System, worker.clone(), &input, output.as_deref()) {
                while worker.check_at(PcmTime::now()) && pair.check_live() {
                    std::thread::sleep(TICK);
                }
                worker.stop(Phase::Stopped);
                drop(pair);
            } else {
                worker.stop(Phase::Unavailable);
            }
        }).is_err() {
            gate.stop(Phase::Unavailable);
            gate.done.store(true, Ordering::Release);
            return Err(());
        }
        Ok(Self { gate })
    }

    pub fn keep_visible(&self) -> bool { self.gate.keep_at(PcmTime::now()) }
    pub fn readback(&self) -> Readback { self.gate.readback_with(PcmTime::now) }
    /// True only when cancellation retirement and exact worker teardown have
    /// both completed. No heartbeat, device access or consent is granted.
    pub fn released(&self) -> bool { self.gate.released() }
    pub fn stop(&self) { self.gate.stop(Phase::Stopped); }
}
impl Drop for Monitor {
    fn drop(&mut self) { self.stop(); }
}



#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{OnFrame, Pull};
    use std::sync::atomic::AtomicUsize;

    fn route(id: &str) -> DeviceRoute {
        DeviceRoute { id: id.to_owned(), serial: match id { "fixture-mic" => 1, "fixture-mic-next" => 3, _ => 2 }, instance: 3 }
    }

    struct FakeStream {
        route: DeviceRoute,
        input: bool,
        retired: Arc<AtomicBool>,
        input_failure: Arc<AtomicBool>,
        fail_input_on_confirm: bool,
        retired_before_drop: Option<Arc<AtomicBool>>,
    }
    impl FakeStream {
        fn retirement(&self) -> OutputRetirement {
            let retired = self.retired.clone();
            OutputRetirement::new(move || { retired.store(true, Ordering::Release); })
        }
    }
    impl Stream for FakeStream {
        fn route(&self) -> Option<DeviceRoute> {
            (!self.retired.load(Ordering::Acquire)).then(|| self.route.clone())
        }
        fn failure(&self) -> Option<String> {
            if self.input && self.input_failure.load(Ordering::Acquire) {
                return Some("fixture microphone failed".into());
            }
            self.retired.load(Ordering::Acquire).then(|| "fixture retired".into())
        }
        fn confirm_output_route(&self, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
            crate::audio::output_cancelled(cancelled)?;
            if self.fail_input_on_confirm {
                self.input_failure.store(true, Ordering::Release);
            }
            if let Some(error) = self.failure() {
                return Err(error);
            }
            self.route().ok_or_else(|| "fixture output unavailable".into())
        }
        fn local_input_retirement(&self) -> Option<OutputRetirement> {
            self.input.then(|| self.retirement())
        }
        fn output_retirement(&self) -> Option<OutputRetirement> {
            (!self.input).then(|| self.retirement())
        }
    }
    impl Drop for FakeStream {
        fn drop(&mut self) {
            if let Some(witness) = &self.retired_before_drop {
                witness.store(self.retired.load(Ordering::Acquire), Ordering::Release);
            }
            self.retired.store(true, Ordering::Release);
        }
    }

    #[derive(Default)]
    struct Fake {
        input_device: Option<&'static str>,
        capture: Mutex<Option<OnFrame>>,
        pull: Mutex<Option<Pull>>,
        input_retired: Arc<AtomicBool>,
        output_retired: Arc<AtomicBool>,
        output_opens: AtomicUsize,
        wrong_output_route: bool,
        input_failure: Arc<AtomicBool>,
        fail_input_on_confirm: bool,
        before_output_return: Option<Box<dyn Fn() + Send + Sync>>,
        output_retired_before_drop: Arc<AtomicBool>,
    }
    impl Fake {
        fn input_device(&self) -> &str { self.input_device.unwrap_or("fixture-mic") }
        fn emit(&self, data: &[f32]) { (self.capture.lock().unwrap().as_mut().unwrap())(data); }
        fn play(&self) -> [f32; SAMPLES] {
            let mut out = [0.9; SAMPLES];
            (self.pull.lock().unwrap().as_mut().unwrap())(&mut out);
            out
        }
    }
    impl Backend for Fake {
        fn resolve_input(&self, device: Option<&str>) -> Result<Option<DeviceRoute>, String> {
            assert_eq!(device, Some(self.input_device()));
            Ok(Some(route(self.input_device())))
        }
        fn open_input_pinned(&self, device: Option<&str>, expected: Option<&DeviceRoute>, mut on: OnFrame)
            -> Result<Box<dyn Stream>, String> {
            assert_eq!(device, Some(self.input_device()));
            assert_eq!(expected, Some(&route(self.input_device())));
            on(&[0.9; SAMPLES]); // pre-ready PCM must never be metered or queued
            *self.capture.lock().unwrap() = Some(on);
            Ok(Box::new(FakeStream {
                route: route(self.input_device()),
                input: true,
                retired: self.input_retired.clone(),
                input_failure: self.input_failure.clone(),
                fail_input_on_confirm: false,
                retired_before_drop: None,
            }))
        }
        fn open_input(&self, _: Option<&str>, _: OnFrame) -> Result<Box<dyn Stream>, String> {
            panic!("no unpinned input fallback")
        }
        fn open_output(&self, _: Option<&str>, _: Pull) -> Result<Box<dyn Stream>, String> {
            panic!("no unpinned output fallback")
        }
        fn resolve_local_output(&self, device: &str, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
            assert!(!cancelled.load(Ordering::Acquire));
            assert_eq!(device, "fixture-out");
            Ok(route(device))
        }
        fn open_local_output(&self, device: &str, expected: &DeviceRoute, mut pull: Pull,
            cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
            assert!(!cancelled.load(Ordering::Acquire));
            assert_eq!(expected, &route(device));
            let mut startup = [0.9; SAMPLES];
            pull(&mut startup);
            assert!(startup.iter().all(|&sample| sample == 0.0));
            self.output_opens.fetch_add(1, Ordering::Relaxed);
            *self.pull.lock().unwrap() = Some(pull);
            let mut observed = route(device);
            if self.wrong_output_route { observed.serial += 1; }
            if let Some(before_return) = &self.before_output_return { before_return(); }
            Ok(Box::new(FakeStream {
                route: observed,
                input: false,
                retired: self.output_retired.clone(),
                input_failure: self.input_failure.clone(),
                fail_input_on_confirm: self.fail_input_on_confirm,
                retired_before_drop: Some(self.output_retired_before_drop.clone()),
            }))
        }
    }

    #[test]
    fn w52_local_mic_fake_pair_seals_startup_caps_single_frame_and_retires_both() {
        let fake = Fake::default();
        let gate = Arc::new(Gate::fixture(true, PcmTime::now()));
        let pair = open_pair(&fake, gate.clone(), "fixture-mic", Some("fixture-out")).unwrap();
        assert_eq!(gate.readback(gate.now()).level, None);
        fake.emit(&[0.5; SAMPLES]);
        assert_eq!(gate.readback(gate.now()).level, Some(50));
        assert!(fake.play().iter().all(|&v| (v - MONITOR_GAIN * 0.5).abs() < 0.0001));
        assert!(fake.play().iter().all(|&v| v == 0.0)); // consume once
        fake.emit(&[20.0; SAMPLES]);
        assert!(fake.play().iter().all(|&v| v <= MONITOR_GAIN));
        fake.emit(&[f32::NAN; SAMPLES]);
        assert_eq!(gate.readback(gate.now()).level, None);
        fake.emit(&[0.9; SAMPLES]);
        gate.stop(Phase::Stopped);
        assert!(fake.input_retired.load(Ordering::Acquire));
        assert!(fake.output_retired.load(Ordering::Acquire));
        // Even a backend-delayed callback from the exact old stream cannot
        // revive level or fill another output frame after the edge.
        fake.emit(&[1.0; SAMPLES]);
        assert!(fake.play().iter().all(|&v| v == 0.0));
        assert_eq!(gate.readback(gate.now()).level, None);
        assert!(!gate.keep_at(gate.now()));
        drop(pair);
    }

    #[test]
    fn w52_local_mic_level_only_never_opens_output_and_route_mismatch_retires_pair() {
        let fake = Fake::default();
        let gate = Arc::new(Gate::fixture(false, PcmTime::now()));
        let pair = open_pair(&fake, gate.clone(), "fixture-mic", None).unwrap();
        fake.emit(&[0.25; SAMPLES]);
        assert_eq!(gate.readback(gate.now()).level, Some(25));
        assert_eq!(fake.output_opens.load(Ordering::Relaxed), 0);
        assert!(gate.data.lock().unwrap().frame.is_none());
        gate.stop(Phase::Stopped);
        drop(pair);

        let replaced = Fake { wrong_output_route: true, ..Fake::default() };
        let gate = Arc::new(Gate::fixture(true, PcmTime::now()));
        assert!(open_pair(&replaced, gate.clone(), "fixture-mic", Some("fixture-out")).is_err());
        assert_eq!(gate.readback(gate.now()).phase, Phase::Unavailable);
        assert!(replaced.input_retired.load(Ordering::Acquire));
        assert!(replaced.output_retired.load(Ordering::Acquire));
        replaced.emit(&[1.0; SAMPLES]);
        assert!(replaced.play().iter().all(|&v| v == 0.0));
    }

    #[test]
    fn w52_local_mic_input_failure_during_output_confirmation_never_opens_pcm_gate() {
        let fake = Fake { fail_input_on_confirm: true, ..Fake::default() };
        let now = PcmTime::now();
        let gate = Arc::new(Gate::fixture(true, now));
        let worker = WorkerDone(gate.clone());

        // The output confirmation succeeds while the already attached input
        // reports a terminal error with its original route receipt still set.
        let pair = open_pair(&fake, gate.clone(), "fixture-mic", Some("fixture-out"));
        assert!(fake.input_failure.load(Ordering::Acquire));
        assert!(pair.is_err(), "terminal input must not become a running monitor");
        assert_eq!(fake.output_opens.load(Ordering::Relaxed), 1);
        assert!(fake.input_retired.load(Ordering::Acquire));
        assert!(fake.output_retired.load(Ordering::Acquire));
        fake.emit(&[1.0; SAMPLES]);
        assert!(fake.play().iter().all(|&v| v == 0.0));
        assert_eq!(gate.readback(now), Readback {
            phase: Phase::Unavailable, level: None, monitoring: false, released: false,
        });
        drop(worker);
        assert!(gate.released());
    }

    #[test]
    fn w52_local_mic_handoff_waits_for_both_stop_proofs_and_never_replays_old_pcm() {
        let now = PcmTime::now();
        let old = Fake::default();
        let gate = Arc::new(Gate::fixture(true, now));
        let worker = WorkerDone(gate.clone());
        let pair = open_pair(&old, gate.clone(), "fixture-mic", Some("fixture-out")).unwrap();
        old.emit(&[0.8; SAMPLES]);
        assert!(gate.readback(now).monitoring);
        // The production liveness check closes both admissions on an input
        // error, even while the old input route receipt is still present.
        old.input_failure.store(true, Ordering::Release);
        assert!(!pair.check_live());
        assert_eq!(gate.readback(now).phase, Phase::Unavailable);
        assert!(old.input_retired.load(Ordering::Acquire));
        assert!(!gate.readback(now).monitoring);
        assert!(gate.readback(now).level.is_none() && !gate.released());
        assert!(old.output_retired.load(Ordering::Acquire));
        old.emit(&[0.9; SAMPLES]);
        assert!(old.play().iter().all(|&x| x == 0.0));
        drop(pair);
        assert!(!gate.released(), "stream Drop alone is not the worker receipt");
        drop(worker);
        assert!(gate.released());
        // New independently admitted worker and memory buffers; old
        // callbacks cannot fill, retire, or meter the replacement.
        let fresh = Fake::default();
        let new_gate = Arc::new(Gate::fixture(true, now));
        let new_pair = open_pair(&fresh, new_gate.clone(), "fixture-mic", Some("fixture-out")).unwrap();
        old.emit(&[1.0; SAMPLES]);
        assert!(fresh.play().iter().all(|&x| x == 0.0));
        assert!(new_gate.readback(now).level.is_none() && new_pair.check_live());
        fresh.emit(&[0.2; SAMPLES]);
        assert!(fresh.play().iter().all(|&x| (x - 0.2 * MONITOR_GAIN).abs() < 0.0001));
        assert!(old.play().iter().all(|&x| x == 0.0));

        // Force the otherwise tiny race between the cancellation CAS and
        // synchronous retirement completion, with no threads or devices.
        let raced = Arc::new(Gate::fixture(false, now));
        raced.cancelled.store(true, Ordering::Release);
        drop(WorkerDone(raced.clone()));
        assert!(!raced.released(), "worker done cannot overtake stop completion");
        raced.stop_complete.store(true, Ordering::Release);
        assert!(raced.released());
    }

    #[test]
    fn w53_m43t_local_mic_input_switch_starts_with_independent_readback() {
        let old_start = PcmTime::now();
        for playback in [false, true] {
            let old = Fake::default();
            let old_gate = Arc::new(Gate::fixture(true, old_start));
            let old_worker = WorkerDone(old_gate.clone());
            let old_pair = open_pair(&old, old_gate.clone(), "fixture-mic", Some("fixture-out")).unwrap();
            old.emit(&[0.92; SAMPLES]);
            assert_eq!(old_gate.readback(old_start), Readback {
                phase: Phase::Running, level: Some(92), monitoring: true, released: false,
            });

            let new_start = after(old_start, TICK);
            old_gate.stop(Phase::Stopped);
            assert_eq!(old_gate.readback(new_start), Readback {
                phase: Phase::Stopped, level: None, monitoring: false, released: false,
            });
            drop(old_pair);
            assert!(!old_gate.released());
            drop(old_worker);
            assert!(old_gate.released());

            let fresh = Fake { input_device: Some("fixture-mic-next"), ..Fake::default() };
            let fresh_gate = Arc::new(Gate::fixture(playback, new_start));
            let fresh_worker = WorkerDone(fresh_gate.clone());
            assert_eq!(fresh_gate.readback(new_start), Readback {
                phase: Phase::Starting, level: None, monitoring: false, released: false,
            });
            let fresh_pair = open_pair(&fresh, fresh_gate.clone(), "fixture-mic-next",
                playback.then_some("fixture-out")).unwrap();
            assert_eq!(fresh_pair.input.as_ref().map(|(_, route)| route), Some(&route("fixture-mic-next")));

            // The previous route can deliver a final callback after the replacement
            // is ready. Neither its loud peak nor its prior playback mode transfers.
            old.emit(&[1.0; SAMPLES]);
            assert_eq!(old.play(), [0.0; SAMPLES]);
            assert_eq!(fresh_gate.readback(new_start), Readback {
                phase: Phase::Running, level: None, monitoring: playback, released: false,
            });
            assert_eq!(fresh.output_opens.load(Ordering::Relaxed), usize::from(playback));

            let measured = after(new_start, TICK);
            fresh_gate.capture_at(&[0.27; SAMPLES], measured);
            old.emit(&[0.99; SAMPLES]);
            if playback {
                let mut pcm = [1.0; SAMPLES];
                fresh_gate.pull_at(&mut pcm, measured);
                assert!(pcm.iter().all(|&sample| (sample - 0.27 * MONITOR_GAIN).abs() < 0.0001));
            }
            let valid = after(measured, SAMPLE_AGE - Duration::from_millis(1));
            assert_eq!(fresh_gate.readback(valid), Readback {
                phase: Phase::Running, level: Some(27), monitoring: playback, released: false,
            });
            let expires = after(measured, SAMPLE_AGE);
            assert_eq!(fresh_gate.readback(expires), Readback {
                phase: Phase::Stopped, level: None, monitoring: false, released: false,
            });
            assert!(fresh.input_retired.load(Ordering::Acquire));
            assert_eq!(fresh.output_retired.load(Ordering::Acquire), playback);
            drop(fresh_pair);
            drop(fresh_worker);
            assert!(fresh_gate.released());
        }
    }



    #[test]
    fn m46d_retirement_callbacks_cannot_emit_the_last_frame_or_touch_replacement() {
        let now = PcmTime::now();
        let old = Arc::new(Gate::fixture(true, now));
        let worker = WorkerDone(old.clone());
        let fresh_start = after(now, TICK);
        let fresh = Fake { input_device: Some("fixture-mic-next"), ..Fake::default() };
        let current = Arc::new(Gate::fixture(true, fresh_start));
        let retired = Arc::new(Mutex::new(Vec::new()));
        let input_retired = retired.clone();
        assert!(old.attach(OutputRetirement::new(move || {
            input_retired.lock().unwrap().push("input");
        }), true));
        let output_retired = retired.clone();
        let old_callback = Arc::downgrade(&old);
        assert!(old.attach(OutputRetirement::new(move || {
            output_retired.lock().unwrap().push("output");
            // A backend can deliver its final capture plus a pull during
            // retirement, before the input handle itself has retired.
            let gate = old_callback.upgrade().unwrap();
            gate.capture_at(&[0.98; SAMPLES], fresh_start);
            let mut last = [1.0; SAMPLES];
            gate.pull_at(&mut last, fresh_start);
            assert_eq!(last, [0.0; SAMPLES]);
            assert_eq!(gate.readback(fresh_start), Readback {
                phase: Phase::Stopped, level: None, monitoring: false, released: false,
            });
        }), false));

        assert!(old.ready());
        old.capture_at(&[0.25; SAMPLES], now);
        let mut before = [0.0; SAMPLES];
        old.pull_at(&mut before, now);
        assert!(before.iter().all(|&x| (x - 0.25 * MONITOR_GAIN).abs() < 0.0001));
        old.capture_at(&[0.75; SAMPLES], now); // not yet consumed when the route resets
        old.stop(Phase::Stopped);
        assert_eq!(*retired.lock().unwrap(), ["output", "input"]);
        assert!(!old.released(), "callbacks alone are not worker teardown");
        drop(worker);
        assert!(old.released());

        let _pair = open_pair(&fresh, current.clone(), "fixture-mic-next", Some("fixture-out")).unwrap();
        old.capture_at(&[0.99; SAMPLES], fresh_start);
        assert_eq!(fresh.play(), [0.0; SAMPLES]);
        assert!(current.readback(fresh_start).level.is_none());
        fresh.emit(&[0.4; SAMPLES]);
        assert!(fresh.play().iter().all(|&x| (x - 0.4 * MONITOR_GAIN).abs() < 0.0001));
        assert_eq!(fresh.play(), [0.0; SAMPLES]);
    }

    #[test]
    fn m57c_late_output_after_stop_or_timeout_retires_before_replacement() {
        for timeout in [false, true] {
            let now = PcmTime::now();
            let old_gate = Arc::new(Gate::fixture(true, now));
            let old_monitor = Monitor { gate: old_gate.clone() };
            let worker = WorkerDone(old_gate.clone());
            let callback_gate = old_gate.clone();
            let cancelled_at = if timeout { after(now, VIEW_LEASE) } else { now };
            let old = Fake {
                // Model a backend returning a stream after the stop edge:
                // input is attached, the backend owns the output callbacks,
                // but the worker has not yet received its retirement handle.
                before_output_return: Some(Box::new(move || {
                    let monitor = Monitor { gate: callback_gate.clone() };
                    if timeout {
                        assert!(!callback_gate.check_at(cancelled_at));
                    } else {
                        monitor.stop();
                    }
                    assert!(!monitor.released(), "stop is not the worker's reap receipt");
                    assert_eq!(callback_gate.readback(cancelled_at), Readback {
                        phase: Phase::Stopped, level: None, monitoring: false, released: false,
                    });
                })),
                ..Fake::default()
            };

            assert!(open_pair(&old, old_gate.clone(), "fixture-mic", Some("fixture-out")).is_err());
            assert_eq!(old.output_opens.load(Ordering::Relaxed), 1);
            assert!(old.input_retired.load(Ordering::Acquire));
            assert!(old.output_retired_before_drop.load(Ordering::Acquire),
                "a late output must be sealed before its stream destructor can block");
            assert!(!old_monitor.released(), "even dropping the late pair is not worker done");
            drop(worker);
            assert!(old_monitor.released());

            let replacement_at = after(cancelled_at, TICK);
            let current_gate = Arc::new(Gate::fixture(true, replacement_at));
            let current = Fake::default();
            let _pair = open_pair(&current, current_gate.clone(), "fixture-mic", Some("fixture-out")).unwrap();
            let previous_read = old_gate.readback(replacement_at);
            assert_eq!(previous_read, Readback {
                phase: Phase::Stopped, level: None, monitoring: false, released: true,
            });
            old_monitor.stop(); // delayed repeat of the original off edge
            old.emit(&[1.0; SAMPLES]); // callbacks still held by the old backend
            assert_eq!(old.play(), [0.0; SAMPLES]);
            assert_eq!(current.play(), [0.0; SAMPLES]);
            assert_eq!(current_gate.readback(replacement_at).level, None);
            current.emit(&[0.3; SAMPLES]);
            assert_eq!(current_gate.readback(replacement_at), Readback {
                phase: Phase::Running, level: Some(30), monitoring: true, released: false,
            });
            assert!(current.play().iter().all(|&v| (v - 0.3 * MONITOR_GAIN).abs() < 0.0001));
            assert_eq!(current.play(), [0.0; SAMPLES]);
            assert!(!current.input_retired.load(Ordering::Acquire));
            assert!(!current.output_retired.load(Ordering::Acquire));
        }
    }

    fn after(at: PcmTime, delta: Duration) -> PcmTime {
        PcmTime { monotonic: at.monotonic + delta, wall: at.wall + delta }
    }
    #[test]
    fn m28w_local_mic_gap_cannot_rearm_between_two_page_observations() {
        let born = PcmTime::now();
        for playback in [false, true] {
            for wall_only in [false, true] {
                let fake = Fake::default();
                let gate = Arc::new(Gate::fixture(playback, born));
                let _pair = open_pair(&fake, gate.clone(), "fixture-mic", playback.then_some("fixture-out")).unwrap();
                gate.capture_at(&[0.4; SAMPLES], born);
                assert_eq!(gate.readback(born).level, Some(40));
                // Silence is still current input just before the cutoff.
                let quiet = after(born, SAMPLE_AGE - Duration::from_millis(1));
                gate.capture_at(&[0.0; SAMPLES], quiet);
                assert_eq!(gate.readback(quiet).level, Some(0));
                let gap = if wall_only {
                    PcmTime { monotonic: quiet.monotonic, wall: quiet.wall + SAMPLE_AGE }
                } else { after(quiet, SAMPLE_AGE) };

                // No UI read, heartbeat or watchdog between these callbacks.
                // The late input must retire the old test before publishing.
                gate.capture_at(&[0.9; SAMPLES], gap);
                assert!(fake.input_retired.load(Ordering::Acquire));
                assert_eq!(fake.output_retired.load(Ordering::Acquire), playback);
                let mut out = [1.0; SAMPLES];
                gate.pull_at(&mut out, gap);
                assert_eq!(out, [0.0; SAMPLES]);
                gate.capture_at(&[0.6; SAMPLES], after(gap, TICK));
                assert_eq!(gate.readback(after(gap, TICK)), Readback {
                    phase: Phase::Stopped, level: None, monitoring: false, released: false,
                });
                assert!(!gate.keep_at(after(gap, TICK)));
            }
        }
    }

    #[test]
    fn m28w_local_mic_readback_times_the_locked_frame_not_an_earlier_draw() {
        let now = PcmTime::now();
        let fake = Fake::default();
        let gate = Arc::new(Gate::fixture(false, now));
        let _pair = open_pair(&fake, gate.clone(), "fixture-mic", None).unwrap();
        let next = after(now, TICK);
        gate.capture_at(&[0.2; SAMPLES], next);
        let read = gate.readback_with(|| {
            // A capture cannot replace the frame after the query samples its
            // time but before it takes the corresponding level snapshot.
            assert!(matches!(gate.data.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
            next
        });
        assert_eq!((read.phase, read.level, read.monitoring), (Phase::Running, Some(20), false));
        assert!(!fake.input_retired.load(Ordering::Acquire));
    }

    #[test]
    fn m28w_local_mic_invalid_input_cannot_hide_a_gap_or_replay_sidetone() {
        let born = PcmTime::now();
        for invalid in [&[f32::NAN; SAMPLES][..], &[0.5; SAMPLES - 1][..]] {
            let fake = Fake::default();
            let gate = Arc::new(Gate::fixture(true, born));
            let _pair = open_pair(&fake, gate.clone(), "fixture-mic", Some("fixture-out")).unwrap();
            fake.emit(invalid); // unavailable startup measurement grants nothing
            assert!(gate.readback(born).level.is_none());
            fake.emit(&[0.5; SAMPLES]);
            fake.emit(invalid);
            fake.emit(&[0.9; SAMPLES]); // before the UI sees either event
            assert!(fake.input_retired.load(Ordering::Acquire));
            assert!(fake.output_retired.load(Ordering::Acquire));
            assert_eq!(fake.play(), [0.0; SAMPLES]);
            let read = gate.readback(born);
            assert_eq!((read.phase, read.level, read.monitoring), (Phase::Stopped, None, false));
        }
    }
    #[test]
    fn w52_local_mic_expiry_suspend_and_stale_frame_are_fail_closed() {
        let fake = Fake::default();
        let born = PcmTime::now();
        let gate = Arc::new(Gate::fixture(true, born));
        let pair = open_pair(&fake, gate.clone(), "fixture-mic", Some("fixture-out")).unwrap();
        gate.capture_at(&[0.5; SAMPLES], born);
        let mut out = [1.0; SAMPLES];
        gate.pull_at(&mut out, after(born, SAMPLE_AGE));
        assert!(out.iter().all(|&v| v == 0.0));
        assert!(!gate.keep_at(after(born, Duration::from_millis(200))));
        assert!(fake.input_retired.load(Ordering::Acquire));
        assert!(fake.output_retired.load(Ordering::Acquire));
        drop(pair);

        // A separate, newly authorized attempt can be warming up with no
        // sample yet. Its independent two-clock view lease still applies.
        let fake = Fake::default();
        let gate = Arc::new(Gate::fixture(true, born));
        let pair = open_pair(&fake, gate.clone(), "fixture-mic", Some("fixture-out")).unwrap();
        assert!(gate.keep_at(after(born, Duration::from_millis(200))));
        let wake = PcmTime { monotonic: after(born, Duration::from_millis(201)).monotonic,
            wall: born.wall + Duration::from_secs(60) };
        assert!(!gate.check_at(wake)); // suspend even if monotonic paused
        assert!(fake.input_retired.load(Ordering::Acquire));
        assert!(fake.output_retired.load(Ordering::Acquire));
        assert!(!gate.keep_at(after(born, Duration::from_millis(202))));
        drop(pair);

        let gate = Gate::new(false, born);
        for i in 1..60 {
            assert!(gate.keep_at(after(born, Duration::from_millis(i * 200))));
        }
        assert!(!gate.keep_at(after(born, MAX_TEST))); // non-sliding hard limit
        assert!(!gate.keep_at(after(born, MAX_TEST + TICK)));
    }
}
