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
use crate::audio::{Backend, System};
use crate::codec::SAMPLE_RATE;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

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

/// Opens output only. Worker owns the stream; dropping the ringer fences the
/// callback immediately, then signals resource release without blocking UI.
pub struct Ringer {
    active: Arc<AtomicBool>,
    stop: Option<mpsc::Sender<()>>,
}
impl Ringer {
    pub fn start(device: Option<String>) -> Self {
        Self::start_with(device, Box::new(System))
    }
    fn start_with(device: Option<String>, backend: Box<dyn Backend>) -> Self {
        let active = Arc::new(AtomicBool::new(true));
        let worker = active.clone();
        let (stop, stopped) = mpsc::channel::<()>();
        let spawned = std::thread::Builder::new()
            .name("voice-ring".into())
            .spawn(move || {
                if !worker.load(Ordering::Acquire) {
                    return;
                }
                let mut index = 0u64;
                let cue = worker.clone();
                let stream = backend.open_output(
                    device.as_deref(),
                    Box::new(move |out| fill_cue(out, &mut index, &cue)),
                );
                match stream {
                    Ok(stream) => {
                        while worker.load(Ordering::Acquire) {
                            if let Some(err) = stream.failure() {
                                tracing::debug!("voice: call cue output ended: {err}");
                                break;
                            }
                            match stopped.recv_timeout(std::time::Duration::from_millis(200)) {
                                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                                _ => break,
                            }
                        }
                        worker.store(false, Ordering::Release);
                        drop(stream);
                    }
                    Err(e) => {
                        tracing::debug!("voice: can't play call cue: {e}");
                    }
                }
                worker.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            active.store(false, Ordering::Release);
        }
        Self {
            active,
            stop: Some(stop),
        }
    }
}
impl Drop for Ringer {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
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
    struct MockStream(mpsc::Sender<()>);
    impl Stream for MockStream {}
    impl Drop for MockStream {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    struct MockOutput {
        opened: mpsc::Sender<(Option<String>, Pull)>,
        dropped: mpsc::Sender<()>,
    }
    impl Backend for MockOutput {
        fn open_input(&self, _: Option<&str>, _: OnFrame) -> Result<Box<dyn Stream>, String> {
            panic!("Ringer must never open input");
        }
        fn open_output(&self, device: Option<&str>, pull: Pull) -> Result<Box<dyn Stream>, String> {
            self.opened
                .send((device.map(str::to_owned), pull))
                .map_err(|_| "test receiver gone".to_owned())?;
            Ok(Box::new(MockStream(self.dropped.clone())))
        }
    }
    #[test]
    fn v6_ring_mock_output_only_drop_fences_callback_and_releases_stream() {
        let (otx, orx) = mpsc::channel();
        let (dtx, drx) = mpsc::channel();
        let ring = Ringer::start_with(
            Some("isolated-output".into()),
            Box::new(MockOutput {
                opened: otx,
                dropped: dtx,
            }),
        );
        let (device, mut callback) = orx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(device.as_deref(), Some("isolated-output"));
        let mut out = [0f32; crate::codec::FRAME];
        callback(&mut out);
        assert!(out.iter().any(|s| s.abs() > 0.01));
        drop(ring);
        callback(&mut out);
        assert!(out.iter().all(|s| *s == 0.0));
        drx.recv_timeout(Duration::from_secs(3)).unwrap();
    }
}
