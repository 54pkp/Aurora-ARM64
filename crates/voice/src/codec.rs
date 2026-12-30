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

//! Opus voice: 48 kHz, mono, 20 ms frames.
use opusic_sys as sys;
use std::ffi::c_int;

pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAME: usize = 960;
pub const MAX_DECODED: usize = 5760;
/// Bounded RTP payload storage; normal 20ms frames are much smaller.
pub(crate) const MAX_PACKET_BYTES: usize = 8192;
fn describe(code: c_int) -> String {
    format!("Opus error {code}")
}
fn valid_packet(p: &[u8]) -> bool {
    !p.is_empty() && p.len() <= MAX_PACKET_BYTES
}

/// Bounded duration hint, not proof that the compressed payload decodes.
pub(crate) fn packet_sample_count(p: &[u8]) -> Option<usize> {
    if !valid_packet(p) {
        return None;
    }
    // SAFETY: p is nonempty, readable for the provided length (at most
    // MAX_PACKET_BYTES, which fits c_int), and SAMPLE_RATE is 48 kHz.
    let n = unsafe {
        sys::opus_packet_get_nb_samples(p.as_ptr(), p.len() as c_int, SAMPLE_RATE as c_int)
    };
    let n = usize::try_from(n).ok()?;
    (1..=MAX_DECODED).contains(&n).then_some(n)
}

pub struct Encoder(*mut sys::OpusEncoder);
// State is owned and accessed only via &mut self.
unsafe impl Send for Encoder {}
impl Encoder {
    pub fn new() -> Result<Self, String> {
        let mut err = 0;
        let st = unsafe {
            sys::opus_encoder_create(SAMPLE_RATE as i32, 1, sys::OPUS_APPLICATION_VOIP, &mut err)
        };
        if st.is_null() || err != sys::OPUS_OK {
            if !st.is_null() {
                unsafe { sys::opus_encoder_destroy(st) };
            }
            return Err(describe(err));
        }
        let e = Self(st);
        for (request, value) in [
            (sys::OPUS_SET_BITRATE_REQUEST, 32_000),
            (sys::OPUS_SET_SIGNAL_REQUEST, sys::OPUS_SIGNAL_VOICE),
            (sys::OPUS_SET_INBAND_FEC_REQUEST, 1),
            (sys::OPUS_SET_PACKET_LOSS_PERC_REQUEST, 5),
            (sys::OPUS_SET_DTX_REQUEST, 1),
        ] {
            let r = unsafe { sys::opus_encoder_ctl(e.0, request, value as c_int) };
            if r != sys::OPUS_OK {
                return Err(describe(r));
            }
        }
        Ok(e)
    }
    /// Exactly 960 finite samples; malformed input cannot panic or reach FFI.
    pub fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize, String> {
        if pcm.len() != FRAME || out.is_empty() || pcm.iter().any(|s| !s.is_finite()) {
            return Err("Invalid Opus input frame or output capacity".into());
        }
        let mut bounded = [0f32; FRAME];
        for (dst, src) in bounded.iter_mut().zip(pcm) {
            *dst = src.clamp(-1.0, 1.0);
        }
        let cap = out.len().min(MAX_PACKET_BYTES);
        let n = unsafe {
            sys::opus_encode_float(
                self.0,
                bounded.as_ptr(),
                FRAME as c_int,
                out.as_mut_ptr(),
                cap as c_int,
            )
        };
        if n < 0 {
            Err(describe(n))
        } else if n == 0 || n as usize > cap {
            Err("Invalid Opus output count".into())
        } else {
            Ok(n as usize)
        }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { sys::opus_encoder_destroy(self.0) }
    }
}

pub struct Decoder(*mut sys::OpusDecoder);
unsafe impl Send for Decoder {}
impl Decoder {
    pub fn new() -> Result<Self, String> {
        let mut err = 0;
        let st = unsafe { sys::opus_decoder_create(SAMPLE_RATE as i32, 1, &mut err) };
        if st.is_null() || err != sys::OPUS_OK {
            if !st.is_null() {
                unsafe { sys::opus_decoder_destroy(st) };
            }
            return Err(describe(err));
        }
        Ok(Self(st))
    }
    /// Restore exactly the same 48 kHz mono state as new(), using the
    /// allocation already owned by this Decoder. Opus create itself calls
    /// init; init clears and initializes that same caller-owned storage.
    pub(crate) fn reset(&mut self) -> bool {
        // SAFETY: this pointer was created for mono by Decoder::new, is
        // exclusively owned and has sufficient size for the identical shape.
        unsafe { sys::opus_decoder_init(self.0, SAMPLE_RATE as i32, 1) == sys::OPUS_OK }
    }

    #[cfg(test)]
    pub(crate) fn allocation_identity(&self) -> usize {
        self.0 as usize
    }

    /// Opus packets can decode to up to 120 ms, split by mixer into 20 ms.
    pub fn decode(&mut self, p: &[u8], out: &mut [f32]) -> Result<usize, String> {
        if !valid_packet(p) || out.len() < FRAME {
            return Err("Invalid Opus payload or PCM buffer".into());
        }
        let cap = out.len().min(MAX_DECODED);
        let n = unsafe {
            sys::opus_decode_float(
                self.0,
                p.as_ptr(),
                p.len() as c_int,
                out.as_mut_ptr(),
                cap as c_int,
                0,
            )
        };
        Self::finish(n, &mut out[..cap])
    }
    pub fn recover(&mut self, p: &[u8], out: &mut [f32]) -> Result<usize, String> {
        if !valid_packet(p) || out.len() < FRAME {
            return Err("Invalid Opus FEC payload or PCM buffer".into());
        }
        let n = unsafe {
            sys::opus_decode_float(
                self.0,
                p.as_ptr(),
                p.len() as c_int,
                out.as_mut_ptr(),
                FRAME as c_int,
                1,
            )
        };
        Self::finish(n, &mut out[..FRAME])
    }
    pub fn conceal(&mut self, out: &mut [f32]) -> Result<usize, String> {
        if out.len() < FRAME {
            return Err("Opus PLC requires 960 samples".into());
        }
        let n = unsafe {
            sys::opus_decode_float(
                self.0,
                std::ptr::null(),
                0,
                out.as_mut_ptr(),
                FRAME as c_int,
                0,
            )
        };
        Self::finish(n, &mut out[..FRAME])
    }
    fn finish(n: c_int, out: &mut [f32]) -> Result<usize, String> {
        if n < 0 {
            return Err(describe(n));
        }
        let n = n as usize;
        if n == 0 || n > out.len() {
            return Err("Invalid Opus PCM count".into());
        }
        for s in &mut out[..n] {
            *s = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        Ok(n)
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { sys::opus_decoder_destroy(self.0) }
    }
}

/// Original unpitched amplitude-varying static / speech mock. No audio file,
/// recording, musical oscillator, melody or protected material.
#[cfg(test)]
pub(crate) fn synthetic_speech(frame: usize) -> Vec<f32> {
    (0..FRAME)
        .map(|i| {
            let n = (frame as u64)
                .wrapping_mul(FRAME as u64)
                .wrapping_add(i as u64);
            let mut x = n.wrapping_add(0x9e3779b97f4a7c15);
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
            x ^= x >> 31;
            let unit = (x >> 40) as f32 / 16_777_215.0 * 2.0 - 1.0;
            unit * if (frame / 4) % 3 == 2 { 0.18 } else { 0.5 }
        })
        .collect()
}
#[cfg(test)]
pub(crate) fn rms(pcm: &[f32]) -> f32 {
    if pcm.is_empty() {
        return 0.0;
    }
    (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len() as f32).sqrt()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v6_codec_mock_speech_roundtrip() {
        let (mut e, mut d) = (Encoder::new().unwrap(), Decoder::new().unwrap());
        let mut heard = Vec::new();
        for f in 0..40 {
            let mut p = [0u8; 500];
            let n = e.encode(&synthetic_speech(f), &mut p).unwrap();
            let mut pcm = [0f32; FRAME];
            assert_eq!(d.decode(&p[..n], &mut pcm).unwrap(), FRAME);
            assert!(pcm.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            heard.extend_from_slice(&pcm);
        }
        assert!(rms(&heard[FRAME * 5..]) > 0.0);
    }
    #[test]
    fn v6_codec_silence_dtx_and_loss_recovery() {
        let (mut e, mut d) = (Encoder::new().unwrap(), Decoder::new().unwrap());
        let mut tiny = 0;
        for f in 0..100 {
            let mut p = [0u8; 500];
            let n = e.encode(&[0.0; FRAME], &mut p).unwrap();
            if f >= 50 && n <= 2 {
                tiny += 1;
            }
            assert_eq!(d.decode(&p[..n], &mut [0f32; FRAME]).unwrap(), FRAME);
        }
        assert!(tiny >= 40);
        for f in 0..20 {
            let mut p = [0u8; 500];
            let n = e.encode(&synthetic_speech(f), &mut p).unwrap();
            if f != 17 {
                let mut pcm = [0f32; FRAME];
                if f == 18 {
                    assert_eq!(d.recover(&p[..n], &mut pcm).unwrap(), FRAME);
                }
                assert_eq!(d.decode(&p[..n], &mut pcm).unwrap(), FRAME);
            }
        }
        let mut pcm = [0f32; FRAME];
        assert_eq!(d.conceal(&mut pcm).unwrap(), FRAME);
        assert!(pcm.iter().all(|s| s.is_finite()));
    }
    #[test]
    fn w52_voice_codec_continuous_pulse_and_silence_keep_frame_duration() {
        let (mut e, mut reference, mut d) = (
            Encoder::new().unwrap(), Encoder::new().unwrap(), Decoder::new().unwrap(),
        );
        let mut total = 0;
        for f in 0..140 {
            let mut pcm = [0.0; FRAME];
            // Across consecutive 20 ms boundaries; original non-musical
            // pulses, including saturation and a sustained silence/DTX phase.
            if f < 4 || f >= 120 {
                pcm[..16].fill(-1.5);
                pcm[FRAME - 16..].fill(1.5);
            }
            let bounded = pcm.map(|v: f32| v.clamp(-1.0, 1.0));
            let (mut p, mut r) = ([0u8; 500], [0u8; 500]);
            let n = e.encode(&pcm, &mut p).unwrap();
            let reference_n = reference.encode(&bounded, &mut r).unwrap();
            assert_eq!(&p[..n], &r[..reference_n], "frame {f}: same bounded encoder input");
            assert_eq!(packet_sample_count(&p[..n]), Some(FRAME), "frame {f}: RTP duration");
            let mut decoded = [0f32; MAX_DECODED];
            let samples = d.decode(&p[..n], &mut decoded).unwrap();
            assert_eq!(samples, FRAME, "frame {f}: decoded duration");
            assert!(decoded[..samples].iter().all(|v| v.is_finite() && v.abs() <= 1.0));
            total += samples;
        }
        assert_eq!(total as u64 * 1000, 140 * 20 * u64::from(SAMPLE_RATE));
    }

    #[test]
    fn m28k_decoder_reinitialization_reuses_storage_and_matches_fresh_state() {
        let mut encoder = Encoder::new().unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut packet = [0u8; MAX_PACKET_BYTES];
        let mut pcm = [0.0; MAX_DECODED];
        let identity = decoder.allocation_identity();
        for tick in 0..4 {
            let n = encoder.encode(&synthetic_speech(tick), &mut packet).unwrap();
            assert_eq!(decoder.decode(&packet[..n], &mut pcm).unwrap(), FRAME);
        }
        assert_eq!(decoder.conceal(&mut pcm).unwrap(), FRAME);
        // Fresh decoder of the same input shape is the previous reset
        // behavior. The reused native allocation must have that exact state.
        let mut fresh = Decoder::new().unwrap();
        assert!(decoder.reset());
        assert_eq!(decoder.allocation_identity(), identity);
        for tick in 4..8 {
            let n = encoder.encode(&synthetic_speech(tick), &mut packet).unwrap();
            let mut expected = [0.0; MAX_DECODED];
            assert_eq!(decoder.decode(&packet[..n], &mut pcm).unwrap(), FRAME);
            assert_eq!(fresh.decode(&packet[..n], &mut expected).unwrap(), FRAME);
            assert_eq!(&pcm[..FRAME], &expected[..FRAME]);
        }
    }

    #[test]
    fn v6_codec_rejects_invalid_buffers_before_ffi() {
        let (mut e, mut d) = (Encoder::new().unwrap(), Decoder::new().unwrap());
        let mut p = [0u8; 500];
        assert!(e.encode(&[0.0; FRAME - 1], &mut p).is_err());
        assert!(e.encode(&[f32::NAN; FRAME], &mut p).is_err());
        assert!(e.encode(&[0.0; FRAME], &mut []).is_err());
        let n = e.encode(&[0.0; FRAME], &mut p).unwrap();
        let mut short = [0f32; FRAME - 1];
        assert!(d.decode(&p[..n], &mut short).is_err());
        assert!(d.recover(&p[..n], &mut short).is_err());
        assert!(d.conceal(&mut short).is_err());
        let mut good = [0f32; FRAME];
        assert!(d.decode(&[], &mut good).is_err());
        assert!(d.recover(&[], &mut good).is_err());
        assert!(d.decode(&vec![0; MAX_PACKET_BYTES + 1], &mut good).is_err());
        assert_eq!(d.decode(&p[..n], &mut good).unwrap(), FRAME);
    }
}
