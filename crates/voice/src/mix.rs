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

//! Bounded per-SSRC jitter buffer, PLC/FEC and 20ms mono output.
use crate::codec::{Decoder, FRAME, MAX_DECODED, MAX_PACKET_BYTES};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

const PREBUFFER: usize = 2;
const MAX_QUEUE: usize = 15;
const KEEP_AFTER_SKIP: usize = 4;
const MAX_CONCEAL: u32 = 5;
const MAX_SPEAKERS: usize = 64;
const TALKING_LEVEL: f32 = 0.012;
const TALKING_HOLD: u32 = 15;
fn sane_gain(g: f32) -> f32 {
    if g.is_finite() {
        g.clamp(0.0, 4.0)
    } else {
        0.0
    }
}

struct Speaker {
    decoder: Decoder,
    queue: BTreeMap<u64, Vec<u8>>,
    next: Option<u64>,
    // Survives idle; reject late replay, not merely next-cursor duplicates.
    played_through: Option<u64>,
    decoded: VecDeque<f32>,
    concealed: u32,
    gain: f32,
    talking: u32,
}
impl Speaker {
    fn new(gain: f32) -> Result<Self, String> {
        Ok(Self {
            decoder: Decoder::new()?,
            queue: BTreeMap::new(),
            next: None,
            played_through: None,
            decoded: VecDeque::new(),
            concealed: 0,
            gain: sane_gain(gain),
            talking: 0,
        })
    }
    fn reset_decoder(&mut self) -> bool {
        self.decoded.clear();
        self.concealed = 0;
        match Decoder::new() {
            Ok(d) => {
                self.decoder = d;
                true
            }
            Err(e) => {
                tracing::debug!("voice: decoder reset: {e}");
                self.queue.clear();
                self.next = None;
                false
            }
        }
    }
    fn clear_pending_audio(&mut self) {
        if let Some((&last, _)) = self.queue.last_key_value() {
            self.played_through = Some(self.played_through.map_or(last, |prior| prior.max(last)));
        }
        self.queue.clear();
        self.next = None;
        self.talking = 0;
        self.reset_decoder();
    }
    fn push(&mut self, seq: u64, p: &[u8]) {
        if p.is_empty()
            || p.len() > MAX_PACKET_BYTES
            || seq == u64::MAX
            || self.played_through.is_some_and(|last| seq <= last)
            || self.next.is_some_and(|n| seq < n)
            || self.queue.contains_key(&seq)
        {
            return;
        }
        self.queue.insert(seq, p.to_vec());
        if self.queue.len() > MAX_QUEUE {
            while self.queue.len() > KEEP_AFTER_SKIP {
                if let Some((old, _)) = self.queue.pop_first() {
                    self.played_through =
                        Some(self.played_through.map_or(old, |prior| prior.max(old)));
                }
            }
            // Drop lagged decoded audio and predictor on a catch-up skip.
            if self.reset_decoder() {
                self.next = self.queue.keys().next().copied();
            }
        }
    }
    fn advance(&mut self, seq: u64) {
        self.played_through = Some(seq);
        self.next = seq.checked_add(1).filter(|n| *n != u64::MAX);
    }
    fn decode_next(&mut self) -> bool {
        let mut pcm = [0f32; MAX_DECODED];
        let mut next = match self.next {
            Some(n) => n,
            None => {
                if self.queue.len() < PREBUFFER {
                    return false;
                }
                if !self.reset_decoder() {
                    return false;
                }
                let Some(&first) = self.queue.keys().next() else {
                    return false;
                };
                self.next = Some(first);
                first
            }
        };
        // Bound both contiguous loss and a hostile or long sequence jump.
        if let Some(&first) = self.queue.keys().next() {
            if first > next
                && (first - next > u64::from(MAX_CONCEAL) || self.concealed >= MAX_CONCEAL)
            {
                self.played_through = first.checked_sub(1);
                if !self.reset_decoder() {
                    return false;
                }
                next = first;
                self.next = Some(first);
            }
        } else if self.concealed >= MAX_CONCEAL {
            self.next = None;
            self.concealed = 0;
            self.decoded.clear();
            return false;
        }
        let n = if let Some(packet) = self.queue.remove(&next) {
            self.concealed = 0;
            self.decoder.decode(&packet, &mut pcm)
        } else {
            self.concealed += 1;
            match next.checked_add(1).and_then(|n| self.queue.get(&n)) {
                Some(after) => self.decoder.recover(after, &mut pcm),
                None => self.decoder.conceal(&mut pcm),
            }
        };
        self.advance(next);
        match n {
            Ok(n) if n > 0 && n <= MAX_DECODED => {
                self.decoded.extend(&pcm[..n]);
                true
            }
            Ok(_) => false,
            Err(e) => {
                tracing::debug!("voice: {e}");
                false
            }
        }
    }
    fn mix_into(&mut self, out: &mut [f32], muted: bool) {
        // A malformed or short packet cannot cause unbounded callback work.
        for _ in 0..MAX_QUEUE {
            if self.decoded.len() >= FRAME || !self.decode_next() {
                break;
            }
        }
        if self.decoded.len() < FRAME {
            if self.next.is_none() {
                self.decoded.clear();
            }
            self.talking = self.talking.saturating_sub(1);
            return;
        }
        let mut power = 0.0;
        for slot in out.iter_mut().take(FRAME) {
            let s = self.decoded.pop_front().unwrap_or(0.0);
            power += s * s;
            if !muted { *slot += s * self.gain; }
        }
        if (power / FRAME as f32).sqrt() > TALKING_LEVEL {
            self.talking = TALKING_HOLD;
        } else {
            self.talking = self.talking.saturating_sub(1);
        }
    }
}

/// Per-stream ID (SSRC), not user or account ID.
#[derive(Default)]
pub struct Mixer {
    speakers: HashMap<u32, Speaker>,
    gains: HashMap<u32, f32>,
    muted: HashSet<u32>,
    master: f32,
    deaf: bool,
}
impl Mixer {
    pub fn new(master: f32) -> Self {
        Self {
            master: sane_gain(master),
            ..Default::default()
        }
    }
    pub fn push(&mut self, ssrc: u32, seq: u64, payload: &[u8]) {
        if payload.is_empty() || payload.len() > MAX_PACKET_BYTES || seq == u64::MAX {
            return;
        }
        if !self.speakers.contains_key(&ssrc) {
            if self.speakers.len() >= MAX_SPEAKERS {
                return;
            }
            match Speaker::new(self.gains.get(&ssrc).copied().unwrap_or(1.0)) {
                Ok(s) => {
                    self.speakers.insert(ssrc, s);
                }
                Err(e) => {
                    tracing::warn!("voice: no decoder: {e}");
                    return;
                }
            }
        }
        if let Some(s) = self.speakers.get_mut(&ssrc) {
            s.push(seq, payload);
        }
    }
    pub fn set_gain(&mut self, ssrc: u32, gain: f32) {
        let g = sane_gain(gain);
        if self.gains.contains_key(&ssrc) || self.gains.len() < MAX_SPEAKERS {
            self.gains.insert(ssrc, g);
        }
        if let Some(s) = self.speakers.get_mut(&ssrc) {
            s.gain = g;
        }
    }
    pub fn set_muted(&mut self, ssrc: u32, muted: bool) {
        if !muted { self.muted.remove(&ssrc); }
        else if self.muted.len() < MAX_SPEAKERS { self.muted.insert(ssrc); }
    }
    /// A recovered transport must not play queued samples from before loss.
    pub fn clear_received_audio(&mut self) {
        for speaker in self.speakers.values_mut() { speaker.clear_pending_audio(); }
    }
    pub fn set_master(&mut self, gain: f32) {
        self.master = sane_gain(gain);
    }
    pub fn set_deaf(&mut self, deaf: bool) {
        self.deaf = deaf;
    }
    /// Drop departed session SSRCs. Caller still gates expected ingress.
    pub fn retain(&mut self, ssrcs: &[u32]) {
        self.speakers.retain(|id, _| ssrcs.contains(id));
        self.gains.retain(|id, _| ssrcs.contains(id));
        self.muted.retain(|id| ssrcs.contains(id));
    }
    /// Exact playback frame; incompatible backend shape is silent without advancing.
    pub fn pull(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        if out.len() != FRAME {
            return;
        }
        for (id, s) in &mut self.speakers {
            s.mix_into(out, self.muted.contains(id));
        }
        if self.deaf {
            out.fill(0.0);
            return;
        }
        for s in out.iter_mut() {
            *s = soft_clip(*s * self.master);
        }
    }
    pub fn talking(&self) -> Vec<u32> {
        let mut v: Vec<_> = self
            .speakers
            .iter()
            .filter(|(_, s)| s.talking > 0)
            .map(|(id, _)| *id)
            .collect();
        v.sort_unstable();
        v
    }
}
fn soft_clip(s: f32) -> f32 {
    if !s.is_finite() {
        0.0
    } else if s.abs() <= 0.8 {
        s
    } else {
        s.signum() * (0.8 + 0.2 * (1.0 - (-(s.abs() - 0.8) / 0.2).exp()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{Encoder, rms, synthetic_speech};
    fn packets(n: usize) -> Vec<Vec<u8>> {
        let mut e = Encoder::new().unwrap();
        (0..n)
            .map(|f| {
                let mut p = [0u8; 500];
                let n = e.encode(&synthetic_speech(f), &mut p).unwrap();
                p[..n].to_vec()
            })
            .collect()
    }
    fn pull(m: &mut Mixer) -> [f32; FRAME] {
        let mut out = [0.0; FRAME];
        m.pull(&mut out);
        out
    }
    #[test]
    fn v6_mix_reorder_duplicate_and_prebuffer() {
        let p = packets(20);
        let mut a = Mixer::new(1.0);
        let mut b = Mixer::new(1.0);
        a.push(1, 0, &p[0]);
        assert_eq!(rms(&pull(&mut a)), 0.0);
        for i in (0..20).step_by(2) {
            a.push(1, i as u64, &p[i]);
            a.push(1, i as u64 + 1, &p[i + 1]);
            b.push(1, i as u64 + 1, &p[i + 1]);
            b.push(1, i as u64, &p[i]);
            b.push(1, i as u64, &p[i + 1]);
            assert_eq!(pull(&mut a), pull(&mut b));
            assert_eq!(pull(&mut a), pull(&mut b));
        }
    }
    #[test]
    fn v6_mix_fec_bounded_gap_and_late_replay() {
        let p = packets(6);
        let mut m = Mixer::new(1.0);
        m.push(1, 100, &p[0]);
        m.push(1, 102, &p[2]);
        pull(&mut m);
        assert_eq!(m.speakers[&1].next, Some(101));
        assert!(pull(&mut m).iter().all(|s| s.is_finite()));
        assert_eq!(m.speakers[&1].concealed, 1);
        assert_eq!(m.speakers[&1].next, Some(102));
        pull(&mut m);
        assert_eq!(m.speakers[&1].concealed, 0);
        m.push(1, 1_000_000, &p[3]);
        pull(&mut m);
        assert_eq!(m.speakers[&1].next, Some(1_000_001));
        assert_eq!(m.speakers[&1].concealed, 0);
        for _ in 0..MAX_CONCEAL + TALKING_HOLD + 2 {
            pull(&mut m);
        }
        assert_eq!(m.speakers[&1].next, None);
        assert!(m.talking().is_empty());
        m.push(1, 1_000_000, &p[3]);
        assert!(m.speakers[&1].queue.is_empty());
    }
    #[test]
    fn v6_mix_bounded_queue_payload_streams_and_gain_records() {
        let p = packets(1);
        let mut m = Mixer::new(1.0);
        m.push(1, 0, &[]);
        m.push(1, 0, &vec![0; MAX_PACKET_BYTES + 1]);
        m.push(1, u64::MAX, &p[0]);
        assert!(m.speakers.is_empty());
        for seq in 0..100 {
            m.push(1, seq, &p[0]);
        }
        assert!(m.speakers[&1].queue.len() <= MAX_QUEUE);
        for id in 2..1000 {
            m.push(id, 0, &p[0]);
            m.set_gain(id, 2.0);
        }
        assert_eq!(m.speakers.len(), MAX_SPEAKERS);
        assert!(m.gains.len() <= MAX_SPEAKERS);
        m.retain(&[1]);
        assert_eq!(m.speakers.len(), 1);
        assert!(m.gains.keys().all(|&id| id == 1));
    }
    #[test]
    fn w15_person_mute_preserves_gain_and_clears_departed_ssrc() {
        let p = packets(18);
        let mut m = Mixer::new(1.0);
        m.set_gain(7, 2.5);
        m.set_muted(7, true);
        for seq in 0..8 {
            m.push(7, seq as u64, &p[seq]);
            assert_eq!(rms(&pull(&mut m)), 0.0);
        }
        assert_eq!(m.gains[&7], 2.5);
        m.set_muted(7, false);
        let mut heard = false;
        for seq in 8..18 {
            m.push(7, seq as u64, &p[seq]);
            heard |= rms(&pull(&mut m)) > 0.0;
        }
        assert!(heard);
        m.set_muted(7, true);
        m.clear_received_audio();
        assert_eq!(m.gains[&7], 2.5);
        assert!(m.muted.contains(&7));
        assert_eq!(rms(&pull(&mut m)), 0.0);
        m.retain(&[]);
        assert!(!m.muted.contains(&7) && !m.gains.contains_key(&7));
    }

    #[test]
    fn v6_mix_wrong_shape_gain_deafen_and_clip() {
        let p = packets(30);
        let mut m = Mixer::new(4.0);
        m.set_gain(1, 0.0);
        m.push(1, 0, &p[0]);
        m.push(1, 1, &p[1]);
        let mut wrong = [1.0; FRAME - 1];
        m.pull(&mut wrong);
        assert!(wrong.iter().all(|&s| s == 0.0));
        assert_eq!(m.speakers[&1].next, None);
        assert_eq!(rms(&pull(&mut m)), 0.0);
        m.set_gain(1, f32::NAN);
        assert_eq!(rms(&pull(&mut m)), 0.0);
        m.retain(&[]);
        m.set_gain(2, 4.0);
        m.set_gain(3, 4.0);
        let mut heard = Vec::new();
        for (seq, packet) in p.iter().enumerate() {
            m.push(2, seq as u64, packet);
            m.push(3, seq as u64, packet);
            heard.extend_from_slice(&pull(&mut m));
        }
        assert!(heard.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(rms(&heard) > 0.0);
        m.set_deaf(true);
        assert_eq!(rms(&pull(&mut m)), 0.0);
        assert_eq!(soft_clip(f32::NAN), 0.0);
        assert_eq!(soft_clip(f32::INFINITY), 0.0);
        assert_eq!(soft_clip(0.5), 0.5);
    }
}
