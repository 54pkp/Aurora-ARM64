// SPDX-License-Identifier: MIT
// Ported from SteamInRust at 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8.
// Copyright (c) 2026 SteamInRust contributors
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

//! Output-only call cue: original, short, unpitched noise and silence.
//! No external audio, recording, tune, or oscillator.
use crate::audio::{Backend, OutputRetirement, System};
use crate::codec::SAMPLE_RATE;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

const BURST_SAMPLES: u64 = SAMPLE_RATE as u64 * 90 / 1000;
const PERIOD_SAMPLES: u64 = SAMPLE_RATE as u64 * 3;
const FADE_SAMPLES: u64 = SAMPLE_RATE as u64 * 6 / 1000;
const VOLUME: f32 = 0.04;

fn noise_sample(index: u64) -> f32 {
    let pos = index % PERIOD_SAMPLES;
    if pos >= BURST_SAMPLES {
        return 0.0;
    }
    let envelope = pos.min(BURST_SAMPLES - 1 - pos).min(FADE_SAMPLES) as f32 / FADE_SAMPLES as f32;
    // Independent pseudo-random samples, not a tonal waveform or the
    // upstream ringtone. Fade endpoints avoid an abrupt discontinuity.
    let mut x = index.wrapping_add(0xa0761d6478bd642f);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^= x >> 31;
    ((x >> 40) as f32 / 16_777_215.0 * 2.0 - 1.0) * VOLUME * envelope
}
fn fill_cue(out: &mut [f32], index: &mut u64, active: &AtomicBool) {
    out.fill(0.0);
    if !active.load(Ordering::Acquire) {
        return;
    }
    for s in out.iter_mut() {
        *s = noise_sample(*index);
        *index = index.wrapping_add(1);
    }
    if !active.load(Ordering::Acquire) {
        out.fill(0.0);
    }
}

/// A pending cue stays silent until the exact stream's route is confirmed.
/// Publish the retirement handle before that check so cancellation can close
/// write admission even while the worker is still confirming the route.
#[derive(Default)]
struct CueState {
    cancelled: AtomicBool,
    active: AtomicBool,
    retirement: Mutex<Option<OutputRetirement>>,
}
impl CueState {
    fn register_output(&self, handle: OutputRetirement) -> bool {
        let mut live = self.retirement.lock().unwrap_or_else(|p| p.into_inner());
        if self.cancelled.load(Ordering::Acquire) || live.is_some() || !handle.is_live() {
            handle.retire();
            return false;
        }
        *live = Some(handle);
        true
    }

    fn activate(&self) -> bool {
        let live = self.retirement.lock().unwrap_or_else(|p| p.into_inner());
        if self.cancelled.load(Ordering::Acquire)
            || self.active.load(Ordering::Acquire)
            || !live.as_ref().is_some_and(OutputRetirement::is_live)
        {
            return false;
        }
        self.active.store(true, Ordering::Release);
        true
    }
    fn retire(&self) {
        self.cancelled.store(true, Ordering::Release);
        let mut live = self.retirement.lock().unwrap_or_else(|p| p.into_inner());
        self.active.store(false, Ordering::Release);
        if let Some(handle) = live.take() {
            // Nonblocking exact-stream retirement; no backend I/O or join.
            handle.retire();
        }
    }
    fn fill(&self, out: &mut [f32], index: &mut u64) {
        if self.cancelled.load(Ordering::Acquire) {
            out.fill(0.0);
            return;
        }
        fill_cue(out, index, &self.active);
        if self.cancelled.load(Ordering::Acquire) {
            out.fill(0.0);
        }
    }
}

/// Opens output only. Worker owns the stream; dropping the ringer fences
/// future cue samples and writes for the registered output, then signals
/// teardown without blocking UI. A late candidate cannot activate. Bytes
/// already admitted to I/O may not be retractable.
pub struct Ringer {
    state: Arc<CueState>,
    stop: Option<mpsc::Sender<()>>,
}
impl Ringer {
    pub fn start(device: Option<String>) -> Self {
        Self::start_with(device, Box::new(System))
    }
    fn start_with(device: Option<String>, backend: Box<dyn Backend>) -> Self {
        let state = Arc::new(CueState::default());
        let worker = state.clone();
        let (stop, stopped) = mpsc::channel::<()>();
        let spawned = std::thread::Builder::new()
            .name("voice-ring".into())
            .spawn(move || {
                if worker.cancelled.load(Ordering::Acquire) {
                    return;
                }
                let mut index = 0u64;
                let cue = worker.clone();
                let stream = backend.open_output_candidate(
                    device.as_deref(),
                    Box::new(move |out| cue.fill(out, &mut index)),
                    &worker.cancelled,
                );
                match stream {
                    Ok(stream) => {
                        let Some(handle) = stream.output_retirement() else {
                            // A callback alone cannot fence a frame already
                            // returned to a backend. Never activate this cue.
                            worker.retire();
                            return;
                        };
                        if !worker.register_output(handle.clone()) {
                            worker.retire();
                            return;
                        }
                        // Readiness is a prior graph observation. The cue
                        // stays silent until the *same* output is rechecked,
                        // just as the Engine does before activating speakers.
                        let route = match stream.confirm_output_route(&worker.cancelled) {
                            Ok(route)
                                if !route.id.is_empty() && route.serial != 0 && route.instance != 0
                                    && device.as_deref().is_none_or(|id| id == route.id.as_str())
                                    && stream.route().as_ref() == Some(&route) => route,
                            result => {
                                if let Err(error) = result {
                                    tracing::debug!("voice: can't confirm call cue output: {error}");
                                }
                                worker.retire();
                                return;
                            }
                        };
                        if !worker.activate() {
                            worker.retire();
                            return;
                        }
                        // The exact output can retire independently of the
                        // route/failure readbacks. A cached matching route
                        // cannot keep this cue active after that fence closes.
                        while !worker.cancelled.load(Ordering::Acquire) && handle.is_live() {
                            if let Some(err) = stream.failure() {
                                tracing::debug!("voice: call cue output ended: {err}");
                                break;
                            }
                            if !handle.is_live() || stream.route().as_ref() != Some(&route)
                                || !handle.is_live()
                            {
                                break;
                            }
                            match stopped.recv_timeout(std::time::Duration::from_millis(200)) {
                                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                                _ => break,
                            }
                        }
                        worker.retire();
                        drop(stream);
                    }
                    Err(e) => {
                        tracing::debug!("voice: can't play call cue: {e}");
                    }
                }
                worker.retire();
            });
        if spawned.is_err() {
            state.retire();
        }
        Self {
            state,
            stop: Some(stop),
        }
    }
}
impl Drop for Ringer {
    fn drop(&mut self) {
        self.state.retire();
        self.stop.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{OnFrame, Pull, Stream};
    use std::time::Duration;
    #[test]
    fn v6_ring_short_bounded_noise_with_silence() {
        let samples: Vec<f32> = (0..BURST_SAMPLES).map(noise_sample).collect();
        assert!(samples.iter().any(|s| s.abs() > 0.01));
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= VOLUME));
        assert_eq!(samples[0], 0.0);
        assert_eq!(*samples.last().unwrap(), 0.0);
        assert!(
            (BURST_SAMPLES..PERIOD_SAMPLES)
                .step_by(73)
                .all(|n| noise_sample(n) == 0.0)
        );
        assert!(
            (PERIOD_SAMPLES..PERIOD_SAMPLES + BURST_SAMPLES).any(|n| noise_sample(n).abs() > 0.01)
        );
        let active = AtomicBool::new(false);
        let mut out = [1.0; crate::codec::FRAME];
        let mut index = 0;
        fill_cue(&mut out, &mut index, &active);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(index, 0);
    }
    struct ConfirmGate {
        entered: mpsc::Sender<()>,
        resume: Mutex<mpsc::Receiver<()>>,
    }

    struct MockStream {
        dropped: mpsc::Sender<()>,
        admitted: Arc<AtomicBool>,
        confirm: bool,
        gate: Option<Arc<ConfirmGate>>,
    }
    impl Stream for MockStream {
        fn route(&self) -> Option<crate::audio::DeviceRoute> {
            Some(crate::audio::DeviceRoute { id: "isolated-output".into(), serial: 10, instance: 1 })
        }

        fn confirm_output_route(&self, cancelled: &AtomicBool) -> Result<crate::audio::DeviceRoute, String> {
            crate::audio::output_cancelled(cancelled)?;
            if let Some(gate) = &self.gate {
                gate.entered.send(()).unwrap();
                gate.resume
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                // Return the prior positive observation even if it arrived late.
                // The ringer owns the final cancellation check.
            }
            if self.confirm {
                Ok(self.route().unwrap())
            } else {
                Err("synthetic graph moved after ready".into())
            }
        }

        fn output_retirement(&self) -> Option<OutputRetirement> {
            let admitted = self.admitted.clone();
            Some(OutputRetirement::new(move || admitted.store(false, Ordering::Release)))
        }
    }
    impl Drop for MockStream {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }
    struct MockOutput {
        opened: mpsc::Sender<(Option<String>, Pull)>,
        dropped: mpsc::Sender<()>,
        admitted: Arc<AtomicBool>,
        confirm: bool,
        gate: Option<Arc<ConfirmGate>>,
    }
    impl Backend for MockOutput {
        fn open_input(&self, _: Option<&str>, _: OnFrame) -> Result<Box<dyn Stream>, String> {
            panic!("Ringer must never open input");
        }
        fn open_output(&self, device: Option<&str>, pull: Pull) -> Result<Box<dyn Stream>, String> {
            self.opened
                .send((device.map(str::to_owned), pull))
                .map_err(|_| "test receiver gone".to_owned())?;
            Ok(Box::new(MockStream {
                dropped: self.dropped.clone(),
                admitted: self.admitted.clone(),
                confirm: self.confirm,
                gate: self.gate.clone(),
            }))
        }
    }
    #[test]
    fn v6_ring_mock_output_only_drop_fences_callback_and_releases_stream() {
        let (otx, orx) = mpsc::channel();
        let (dtx, drx) = mpsc::channel();
        let admitted = Arc::new(AtomicBool::new(true));
        let ring = Ringer::start_with(
            Some("isolated-output".into()),
            Box::new(MockOutput {
                opened: otx,
                dropped: dtx,
                admitted: admitted.clone(),
                confirm: true,
                gate: None,
            }),
        );
        let (device, mut callback) = orx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(device.as_deref(), Some("isolated-output"));
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !ring.state.active.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < until, "cue never activated");
            std::thread::yield_now();
        }
        let mut out = [0f32; crate::codec::FRAME];
        callback(&mut out);
        assert!(out.iter().any(|s| s.abs() > 0.01));
        assert!(admitted.load(Ordering::Acquire));
        let mut tail = [1.0; 17];
        callback(&mut tail);
        assert_eq!(
            tail,
            std::array::from_fn(|i| noise_sample((crate::codec::FRAME + i) as u64))
        );
        drop(ring);
        // The frame above may already have been returned by Pull, but no
        // new backend write permit may be admitted after Drop returns.
        assert!(!admitted.load(Ordering::Acquire));
        callback(&mut out);
        assert!(out.iter().all(|s| *s == 0.0));
        callback(&mut tail);
        assert_eq!(tail, [0.0; 17]);
        drx.recv_timeout(Duration::from_secs(3)).unwrap();
    }

    #[test]
    fn m44b_ring_drop_during_route_confirmation_seals_only_old_stream() {
        let (entered, confirming) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (opened, callbacks) = mpsc::channel();
        let (dropped, ended) = mpsc::channel();
        let old_admitted = Arc::new(AtomicBool::new(true));
        let old = Ringer::start_with(
            Some("isolated-output".into()),
            Box::new(MockOutput {
                opened,
                dropped,
                admitted: old_admitted.clone(),
                confirm: true,
                gate: Some(Arc::new(ConfirmGate {
                    entered,
                    resume: Mutex::new(wait),
                })),
            }),
        );
        let (old_device, mut old_pull) = callbacks.recv_timeout(Duration::from_secs(3)).unwrap();
        confirming.recv_timeout(Duration::from_secs(3)).unwrap();

        let mut out = [1.0; 17];
        old_pull(&mut out);
        assert_eq!(out, [0.0; 17], "unconfirmed cue must not advance");
        assert!(old_admitted.load(Ordering::Acquire));
        drop(old);
        // Capture the exact admission state before allowing the stale graph
        // check to return. Report the assertion after releasing both workers.
        let old_sealed_on_drop = !old_admitted.load(Ordering::Acquire);

        let (opened, callbacks) = mpsc::channel();
        let (dropped, next_ended) = mpsc::channel();
        let next_admitted = Arc::new(AtomicBool::new(true));
        let next = Ringer::start_with(
            old_device.clone(),
            Box::new(MockOutput {
                opened,
                dropped,
                admitted: next_admitted.clone(),
                confirm: true,
                gate: None,
            }),
        );
        let (next_device, mut next_pull) = callbacks.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(next_device, old_device);
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !next.state.active.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < until,
                "successor never activated"
            );
            std::thread::yield_now();
        }
        next_pull(&mut out);
        assert_eq!(out, std::array::from_fn(|i| noise_sample(i as u64)));

        resume.send(()).unwrap();
        ended.recv_timeout(Duration::from_secs(3)).unwrap();
        old_pull(&mut out);
        assert_eq!(
            out, [0.0; 17],
            "late old callback must overwrite the complete buffer"
        );
        assert!(!old_admitted.load(Ordering::Acquire));
        assert!(
            next_admitted.load(Ordering::Acquire),
            "old teardown must not seal successor"
        );
        next_pull(&mut out);
        assert_eq!(
            out,
            std::array::from_fn(|i| noise_sample((out.len() + i) as u64))
        );

        drop(next);
        assert!(!next_admitted.load(Ordering::Acquire));
        next_ended.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(
            old_sealed_on_drop,
            "Drop returned while old unconfirmed output still admitted writes"
        );
    }

    #[test]
    fn w41_cue_ready_on_old_route_never_activates_when_recheck_fails() {
        let (otx, orx) = mpsc::channel();
        let (dtx, drx) = mpsc::channel();
        let admitted = Arc::new(AtomicBool::new(true));
        let ring = Ringer::start_with(
            None,
            Box::new(MockOutput {
                opened: otx,
                dropped: dtx,
                admitted: admitted.clone(),
                confirm: false,
                gate: None,
            }),
        );
        let (_, mut callback) = orx.recv_timeout(Duration::from_secs(3)).unwrap();
        drx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!ring.state.active.load(Ordering::Acquire));
        assert!(!admitted.load(Ordering::Acquire));
        let mut out = [1.0; crate::codec::FRAME];
        callback(&mut out);
        assert!(out.iter().all(|&value| value == 0.0));
    }

    #[test]
    fn w36_cue_pending_and_cancelled_output_never_activates() {
        let old = CueState::default();
        let mut index = 0;
        let mut out = [1.0; crate::codec::FRAME];
        old.fill(&mut out, &mut index);
        assert_eq!(out, [0.0; crate::codec::FRAME]);
        assert_eq!(index, 0);
        old.retire();
        // Simulate a candidate finishing its open after the ring ended.
        let old_admitted = Arc::new(AtomicBool::new(true));
        let old_handle = {
            let old_admitted = old_admitted.clone();
            OutputRetirement::new(move || old_admitted.store(false, Ordering::Release))
        };
        assert!(!old.register_output(old_handle));
        assert!(!old.activate());
        assert!(!old_admitted.load(Ordering::Acquire));
        old.fill(&mut out, &mut index);
        assert_eq!(out, [0.0; crate::codec::FRAME]);
        assert_eq!(index, 0);
        let next = CueState::default();
        let next_admitted = Arc::new(AtomicBool::new(true));
        let next_handle = {
            let next_admitted = next_admitted.clone();
            OutputRetirement::new(move || next_admitted.store(false, Ordering::Release))
        };
        assert!(next.register_output(next_handle));
        assert!(next.activate());
        old.retire(); // delayed worker cleanup cannot close successor
        assert!(next_admitted.load(Ordering::Acquire));
        next.retire();
        assert!(!next_admitted.load(Ordering::Acquire));
    }
    #[test]
    fn w39_ring_uneven_callbacks_equal_contiguous_samples_and_retired_tail_is_silent() {
        let cue = CueState::default();
        assert!(cue.register_output(OutputRetirement::new(|| {})));
        assert!(cue.activate());
        let mut cursor = 0;
        let mut chunked = Vec::new();
        // The cue is output-only; variable synthetic callback lengths are
        // simply adjacent sample positions, not a new burst or channel.
        for count in [1, 7, 959, 3, 960, 0, 17, 962, 5000] {
            let mut buffer = vec![1.0; count];
            cue.fill(&mut buffer, &mut cursor);
            chunked.extend(buffer);
        }
        assert_eq!(cursor as usize, chunked.len());
        for (i, sample) in chunked.into_iter().enumerate() {
            assert_eq!(sample, noise_sample(i as u64));
        }
        cue.retire();
        let before = cursor;
        let mut tail = [1.0; 17];
        cue.fill(&mut tail, &mut cursor);
        assert_eq!(tail, [0.0; 17]);
        assert_eq!(cursor, before);
    }


    #[derive(Clone, Copy)]
    enum StateOnlyChange { RetireHandle, RouteSerial, WaitForStop, Stable }

    struct StateOnlyControl {
        route: Mutex<crate::audio::DeviceRoute>,
        live: AtomicBool,
        admitted: AtomicBool,
        failures: std::sync::atomic::AtomicUsize,
        retire_calls: std::sync::atomic::AtomicUsize,
    }

    impl StateOnlyControl {
        fn new(id: &str, serial: u64) -> Arc<Self> {
            Arc::new(Self {
                route: Mutex::new(crate::audio::DeviceRoute { id:id.into(),serial,instance:1 }),
                live: AtomicBool::new(true),
                admitted: AtomicBool::new(true),
                failures: std::sync::atomic::AtomicUsize::new(0),
                retire_calls: std::sync::atomic::AtomicUsize::new(0),
            })
        }
    }

    struct StateOnlyStream {
        control: Arc<StateOnlyControl>,
        change: StateOnlyChange,
        dropped: mpsc::Sender<()>,
        wait: Option<Arc<ConfirmGate>>,
    }

    impl Stream for StateOnlyStream {
        fn route(&self) -> Option<crate::audio::DeviceRoute> {
            // Deliberately independent observation: a backend can retire
            // its write admission before the route snapshot catches up.
            Some(self.control.route.lock().unwrap().clone())
        }
        fn confirm_output_route(&self, cancelled: &AtomicBool) -> Result<crate::audio::DeviceRoute,String> {
            crate::audio::output_cancelled(cancelled)?;
            Ok(self.route().unwrap())
        }
        fn output_retirement(&self) -> Option<OutputRetirement> {
            let control=self.control.clone();
            let live=control.clone();
            Some(OutputRetirement::with_frame_control(move || {
                control.retire_calls.fetch_add(1,Ordering::AcqRel);
                control.admitted.store(false,Ordering::Release);
            },move || live.live.load(Ordering::Acquire),||{}))
        }
        fn failure(&self) -> Option<String> {
            let n=self.control.failures.fetch_add(1,Ordering::AcqRel);
            match self.change {
                StateOnlyChange::RetireHandle if n==0 => {
                    self.control.live.store(false,Ordering::Release);
                    self.control.admitted.store(false,Ordering::Release);
                    None // no fresh route/failure observation yet
                }
                StateOnlyChange::RouteSerial if n==0 => {
                    self.control.route.lock().unwrap().serial += 1;
                    None
                }
                StateOnlyChange::WaitForStop if n==0 => {
                    let gate=self.wait.as_ref().unwrap();
                    gate.entered.send(()).unwrap();
                    gate.resume.lock().unwrap().recv_timeout(Duration::from_secs(3)).unwrap();
                    Some("synthetic old output ended".into())
                }
                StateOnlyChange::Stable => None,
                // Deterministically let the old implementation unwind too.
                _ => Some("unexpected probe of retired cue".into()),
            }
        }
    }

    impl Drop for StateOnlyStream {
        fn drop(&mut self) { let _=self.dropped.send(()); }
    }

    struct StateOnlyBackend {
        control:Arc<StateOnlyControl>,
        change:StateOnlyChange,
        opened:mpsc::Sender<Option<String>>,
        dropped:mpsc::Sender<()>,
        wait:Option<Arc<ConfirmGate>>,
    }
    impl Backend for StateOnlyBackend {
        fn open_input(&self,_:Option<&str>,_:OnFrame)->Result<Box<dyn Stream>,String>{
            panic!("no input")
        }
        fn open_output(&self,device:Option<&str>,_pull:Pull)->Result<Box<dyn Stream>,String>{
            // State-only; never invoke Pull or render any cue samples.
            self.opened.send(device.map(str::to_owned)).unwrap();
            Ok(Box::new(StateOnlyStream {
                control:self.control.clone(),change:self.change,dropped:self.dropped.clone(),
                wait:self.wait.clone(),
            }))
        }
    }

    fn state_only_ring(device: Option<&str>, control: Arc<StateOnlyControl>,change: StateOnlyChange,
        wait:Option<Arc<ConfirmGate>>)->(Ringer,mpsc::Receiver<()>) {
        let (opened,seen)=mpsc::channel();
        let (dropped,ended)=mpsc::channel();
        let ring=Ringer::start_with(device.map(str::to_owned),Box::new(StateOnlyBackend{
            control,change,opened,dropped,wait,
        }));
        assert_eq!(seen.recv_timeout(Duration::from_secs(3)).unwrap(),device.map(str::to_owned));
        (ring,ended)
    }

    #[test]
    fn m55n_exact_output_retirement_beats_still_matching_route_readback() {
        for choice in [None,Some("same-output")] {
            let control=StateOnlyControl::new("same-output",10);
            let (ring,ended)=state_only_ring(choice,control.clone(),StateOnlyChange::RetireHandle,None);
            ended.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(!ring.state.active.load(Ordering::Acquire));
            assert!(ring.state.cancelled.load(Ordering::Acquire));
            assert!(!control.admitted.load(Ordering::Acquire));
            assert_eq!(control.retire_calls.load(Ordering::Acquire),1);
            assert_eq!(control.failures.load(Ordering::Acquire),1,
                "do not make another stream probe after exact write admission closed");
        }
    }

    #[test]
    fn m55n_route_serial_change_and_late_active_stop_do_not_retire_successor() {
        let old=StateOnlyControl::new("first-output",10);
        let (ring,ended)=state_only_ring(Some("first-output"),old.clone(),StateOnlyChange::RouteSerial,None);
        ended.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(old.route.lock().unwrap().serial,11);
        assert!(!old.admitted.load(Ordering::Acquire));
        assert_eq!(old.retire_calls.load(Ordering::Acquire),1);
        assert!(!ring.state.active.load(Ordering::Acquire));
        drop(ring);

        let old=StateOnlyControl::new("first-output",12);
        let (entered,entered_rx)=mpsc::channel();
        let (resume,resume_rx)=mpsc::channel();
        let (ring,ended)=state_only_ring(Some("first-output"),old.clone(),StateOnlyChange::WaitForStop,
            Some(Arc::new(ConfirmGate{entered,resume:Mutex::new(resume_rx)})));
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(ring.state.active.load(Ordering::Acquire));
        // Decline the old call while its active route probe is still in flight.
        drop(ring);
        assert!(!old.admitted.load(Ordering::Acquire));
        let next=StateOnlyControl::new("next-output",20);
        let (successor,next_ended)=state_only_ring(Some("next-output"),next.clone(),StateOnlyChange::Stable,None);
        let until=std::time::Instant::now()+Duration::from_secs(3);
        while !successor.state.active.load(Ordering::Acquire) {
            assert!(std::time::Instant::now()<until,"successor never activated");
            std::thread::yield_now();
        }
        resume.send(()).unwrap();
        ended.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(old.retire_calls.load(Ordering::Acquire),1);
        assert!(next.admitted.load(Ordering::Acquire));
        assert!(successor.state.active.load(Ordering::Acquire));
        assert_eq!(next.retire_calls.load(Ordering::Acquire),0);
        drop(successor);
        assert!(!next.admitted.load(Ordering::Acquire));
        next_ended.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(next.retire_calls.load(Ordering::Acquire),1);
    }


    #[test]
    fn m55n_explicit_choice_and_invalid_route_never_authorize_cue() {
        for (choice,id,serial,instance) in [
            (Some("requested"),"different",10,1),
            (None,"",10,1),
            (None,"default-output",0,1),
            (None,"default-output",10,0),
        ] {
            let control=StateOnlyControl::new(id,serial);
            control.route.lock().unwrap().instance=instance;
            let (ring,ended)=state_only_ring(choice,control.clone(),StateOnlyChange::Stable,None);
            ended.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(!ring.state.active.load(Ordering::Acquire));
            assert!(ring.state.cancelled.load(Ordering::Acquire));
            assert_eq!(control.failures.load(Ordering::Acquire),0);
            assert!(!control.admitted.load(Ordering::Acquire));
            assert_eq!(control.retire_calls.load(Ordering::Acquire),1);
        }
    }

}
