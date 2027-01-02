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

    // Exercise the actual decoder with ordinary legal packets of differing
    // durations. The local microphone contract remains exactly 20ms.
    #[test]
    fn m43t_codec_duration_switch_and_loss_recovery_survive_short_output() {
        const SENTINEL: f32 = 9.0;
        let encoder = Encoder::new().unwrap();
        let (mut decoder, mut reference) = (Decoder::new().unwrap(), Decoder::new().unwrap());
        let identity = decoder.allocation_identity();
        let mut packet = [0u8; MAX_PACKET_BYTES];
        let mut actual = [SENTINEL; MAX_DECODED + FRAME];
        let mut expected = [SENTINEL; MAX_DECODED + FRAME];
        let lengths = [
            FRAME, FRAME / 8, FRAME / 4, FRAME / 2, FRAME * 2, FRAME * 3,
            MAX_DECODED, FRAME, FRAME, FRAME, FRAME / 2, FRAME, FRAME * 2, FRAME,
        ];
        let mut lost = false;
        for (tick, len) in lengths.into_iter().enumerate() {
            let mut input = [0.0; MAX_DECODED];
            for (idx, chunk) in input.chunks_mut(FRAME).enumerate() {
                chunk.copy_from_slice(&synthetic_speech(tick * 6 + idx));
            }
            // SAFETY: valid mono Opus duration, sufficient finite PCM and
            // writable bounded payload; uniquely owned test encoder.
            let count = unsafe {
                sys::opus_encode_float(
                    encoder.0,
                    input.as_ptr(),
                    len as c_int,
                    packet.as_mut_ptr(),
                    packet.len() as c_int,
                )
            };
            assert!(count > 0 && count as usize <= packet.len());
            let p = &packet[..count as usize];
            assert_eq!(packet_sample_count(p), Some(len), "packet {tick}");

            if tick == 7 {
                // Ordinary missing 20ms packet; only the encoder sees it.
                lost = true;
                continue;
            }
            if lost {
                actual.fill(SENTINEL);
                expected.fill(SENTINEL);
                // Reject a short output without consuming the FEC/PLC state.
                assert!(decoder.recover(p, &mut actual[..FRAME - 1]).is_err());
                assert!(actual.iter().all(|&s| s == SENTINEL));
                assert_eq!(decoder.recover(p, &mut actual).unwrap(), FRAME);
                assert_eq!(reference.recover(p, &mut expected).unwrap(), FRAME);
                assert_eq!(actual, expected);
                assert!(actual[..FRAME].iter().all(|s| s.is_finite() && s.abs() <= 1.0));
                assert!(actual[FRAME..].iter().all(|&s| s == SENTINEL));
                lost = false;
            }
            if tick == 11 {
                // A short packet preceded this ordinary 20ms loss interval.
                // The encoder advanced, but only PLC advances the decoder.
                actual.fill(SENTINEL);
                expected.fill(SENTINEL);
                assert!(decoder.conceal(&mut actual[..FRAME - 1]).is_err());
                assert!(actual.iter().all(|&s| s == SENTINEL));
                assert_eq!(decoder.conceal(&mut actual).unwrap(), FRAME);
                assert_eq!(reference.conceal(&mut expected).unwrap(), FRAME);
                assert_eq!(actual, expected);
                assert!(actual[..FRAME].iter().all(|s| s.is_finite() && s.abs() <= 1.0));
                assert!(actual[FRAME..].iter().all(|&s| s == SENTINEL));
                continue;
            }
            actual.fill(SENTINEL);
            expected.fill(SENTINEL);
            // For a valid long packet, a 20ms output passes the wrapper's
            // minimum check but cannot fit the actual decoded duration.
            // Retrying on the same decoder must not skip or alter the frame.
            let short_cap = if len > FRAME { FRAME } else { FRAME - 1 };
            assert!(decoder.decode(p, &mut actual[..short_cap]).is_err(), "packet {tick}");
            assert!(actual.iter().all(|&s| s == SENTINEL), "packet {tick}: short output");
            assert_eq!(decoder.decode(p, &mut actual).unwrap(), len, "packet {tick}");
            assert_eq!(reference.decode(p, &mut expected).unwrap(), len);
            assert_eq!(actual, expected, "packet {tick}: decode state after rejected output");
            assert!(actual[..len].iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            assert!(actual[len..].iter().all(|&s| s == SENTINEL), "packet {tick}: exact output boundary");

            assert_eq!(decoder.allocation_identity(), identity);
        }
        assert!(!lost);
    }


    fn m49g_last_decoded_samples(decoder: &mut Decoder) -> usize {
        let mut samples: c_int = -1;
        // SAFETY: decoder uniquely owns a valid Opus decoder, and this
        // read-only control writes one opus_int32 to the supplied pointer.
        let status = unsafe {
            sys::opus_decoder_ctl(
                decoder.0,
                sys::OPUS_GET_LAST_PACKET_DURATION_REQUEST,
                &mut samples as *mut c_int,
            )
        };
        assert_eq!(status, sys::OPUS_OK);
        usize::try_from(samples).unwrap()
    }

    #[test]
    fn m49g_codec_empty_packet_does_not_advance_short_frame_state_as_plc() {
        const SENTINEL: f32 = 9.0;
        let encoder = Encoder::new().unwrap();
        let mut decoder = Decoder::new().unwrap();
        let silence = [0.0; FRAME / 2];
        let mut packet = [0u8; MAX_PACKET_BYTES];
        // SAFETY: 10 ms is a legal Opus frame; both buffers are sized for
        // the supplied lengths, and only this test accesses the encoder.
        let count = unsafe {
            sys::opus_encode_float(
                encoder.0,
                silence.as_ptr(),
                silence.len() as c_int,
                packet.as_mut_ptr(),
                packet.len() as c_int,
            )
        };
        assert!((1..=packet.len() as c_int).contains(&count));
        let mut pcm = [SENTINEL; MAX_DECODED + 1];
        assert_eq!(
            decoder.decode(&packet[..count as usize], &mut pcm).unwrap(),
            FRAME / 2
        );
        assert!(pcm[FRAME / 2..].iter().all(|&s| s == SENTINEL));
        pcm.fill(SENTINEL);
        assert!(decoder.decode(&[], &mut pcm).is_err());
        assert!(decoder.recover(&[], &mut pcm).is_err());
        assert!(pcm.iter().all(|&s| s == SENTINEL));
        assert_eq!(m49g_last_decoded_samples(&mut decoder), FRAME / 2);
        assert_eq!(decoder.conceal(&mut pcm).unwrap(), FRAME);
        assert_eq!(m49g_last_decoded_samples(&mut decoder), FRAME);
        assert!(pcm[..FRAME].iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(pcm[FRAME..].iter().all(|&s| s == SENTINEL));
    }

    #[test]
    fn m49g_codec_reset_after_consecutive_loss_matches_fresh_continuous_silence() {
        const SENTINEL: f32 = 9.0;
        let (mut encoder, mut decoder) = (Encoder::new().unwrap(), Decoder::new().unwrap());
        let identity = decoder.allocation_identity();
        let mut packet = [0u8; MAX_PACKET_BYTES];
        let silence = [0.0; FRAME];
        let mut output = [SENTINEL; MAX_DECODED + 1];
        // The encoder advances every tick, but three consecutive frames
        // are dropped before they reach the decoder.
        for tick in 0..6 {
            let n = encoder.encode(&silence, &mut packet).unwrap();
            output.fill(SENTINEL);
            let samples = if tick < 3 {
                decoder.decode(&packet[..n], &mut output).unwrap()
            } else {
                decoder.conceal(&mut output).unwrap()
            };
            assert_eq!(samples, FRAME, "tick {tick}");
            assert!(
                output[..samples]
                    .iter()
                    .all(|s| s.is_finite() && s.abs() <= 1.0)
            );
            assert!(output[samples..].iter().all(|&s| s == SENTINEL));
        }
        output.fill(SENTINEL);
        assert!(decoder.decode(&[], &mut output).is_err());
        assert!(output.iter().all(|&s| s == SENTINEL));
        assert_eq!(m49g_last_decoded_samples(&mut decoder), FRAME);
        let mut fresh = Decoder::new().unwrap();
        assert!(decoder.reset());
        assert_eq!(decoder.allocation_identity(), identity);
        assert_eq!(
            m49g_last_decoded_samples(&mut decoder),
            m49g_last_decoded_samples(&mut fresh),
            "reset must retire the old loss duration before the next packet"
        );
        let mut expected = [SENTINEL; MAX_DECODED + 1];
        for tick in 6..12 {
            let n = encoder.encode(&silence, &mut packet).unwrap();
            let p = &packet[..n];
            output.fill(SENTINEL);
            expected.fill(SENTINEL);
            assert_eq!(
                decoder.decode(p, &mut output).unwrap(),
                FRAME,
                "tick {tick}"
            );
            assert_eq!(
                fresh.decode(p, &mut expected).unwrap(),
                FRAME,
                "tick {tick}"
            );
            assert_eq!(output, expected, "tick {tick}: fresh-state equivalence");
            assert!(
                output[..FRAME]
                    .iter()
                    .all(|s| s.is_finite() && s.abs() <= 1.0)
            );
            assert!(output[FRAME..].iter().all(|&s| s == SENTINEL));
        }
    }

    #[test]
    fn m57f_codec_malformed_short_packet_cannot_replace_loss_or_resume_pcm() {
        const SENTINEL: f32 = 9.0;
        // Two equal-length frames require an even payload size. The TOC
        // alone suggests an ordinary 20 ms total, but the decoder must
        // reject the one-byte payload rather than report PCM or run PLC.
        let malformed = [0x01, 0x55];
        assert_eq!(packet_sample_count(&malformed), Some(FRAME));

        let mut encoder = Encoder::new().unwrap();
        let (mut decoder, mut reference) = (Decoder::new().unwrap(), Decoder::new().unwrap());
        let mut packet = [0u8; MAX_PACKET_BYTES];
        let mut pcm = [SENTINEL; MAX_DECODED + 1];
        let mut expected = pcm;

        for tick in 0..4 {
            let n = encoder.encode(&synthetic_speech(tick), &mut packet).unwrap();
            assert_eq!(decoder.decode(&packet[..n], &mut pcm).unwrap(), FRAME);
            assert_eq!(reference.decode(&packet[..n], &mut expected).unwrap(), FRAME);
            assert_eq!(pcm, expected);
        }
        assert!(rms(&pcm[..FRAME]) > 0.0);
        let previous = pcm;
        assert!(decoder.decode(&malformed, &mut pcm).is_err());
        assert_eq!(pcm, previous, "failed ordinary decode published PCM");
        assert!(decoder.recover(&malformed, &mut pcm).is_err());
        assert_eq!(pcm, previous, "failed recovery published PCM");
        assert_eq!(m49g_last_decoded_samples(&mut decoder), FRAME);

        // A missing 20 ms frame advances only the sender. The following
        // valid 2.5 ms CELT packet has no FEC; its recovery must match PLC.
        encoder.encode(&synthetic_speech(4), &mut packet).unwrap();
        let short = &synthetic_speech(5)[..FRAME / 8];
        // SAFETY: a legal mono frame and independent writable packet
        // storage, with the uniquely owned encoder used by this test.
        let len = unsafe {
            sys::opus_encode_float(
                encoder.0,
                short.as_ptr(),
                short.len() as c_int,
                packet.as_mut_ptr(),
                packet.len() as c_int,
            )
        };
        assert!((1..=packet.len() as c_int).contains(&len));
        let next = &packet[..len as usize];
        assert_eq!(packet_sample_count(next), Some(short.len()));
        pcm.fill(SENTINEL);
        expected.fill(SENTINEL);
        assert_eq!(decoder.recover(next, &mut pcm).unwrap(), FRAME);
        assert_eq!(reference.conceal(&mut expected).unwrap(), FRAME);
        assert_eq!(pcm, expected, "malformed packet affected concealment or its tail");
        assert!(pcm[FRAME..].iter().all(|&s| s == SENTINEL));

        // Reuse the exact same buffer with the old 20 ms samples still in
        // it. Only the returned 2.5 ms prefix is newly valid PCM.
        let concealed = pcm;
        assert_eq!(decoder.decode(next, &mut pcm).unwrap(), short.len());
        assert_eq!(reference.decode(next, &mut expected).unwrap(), short.len());
        assert_eq!(pcm, expected);
        assert_eq!(&pcm[short.len()..], &concealed[short.len()..]);

        let n = encoder.encode(&synthetic_speech(6), &mut packet).unwrap();
        assert_eq!(decoder.decode(&packet[..n], &mut pcm).unwrap(), FRAME);
        assert_eq!(reference.decode(&packet[..n], &mut expected).unwrap(), FRAME);
        assert_eq!(pcm, expected);
        assert!(pcm[..FRAME].iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(pcm[FRAME..].iter().all(|&s| s == SENTINEL));
    }

}
