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
use crate::codec::{Decoder, FRAME, MAX_DECODED, MAX_PACKET_BYTES, packet_sample_count};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
use std::sync::{Arc, Weak};

const PREBUFFER: usize = 2;
const SINGLE_PACKET_PREBUFFER: usize = PREBUFFER * FRAME;
// decode_next is called with less than one tick buffered, and can append at
// most one maximum-duration Opus packet. Reserve once on playable ingress.
const DECODE_CAPACITY: usize = FRAME - 1 + MAX_DECODED;
// Opus at 48 kHz has no valid decode shorter than 2.5 ms (120
// samples). A 20 ms tick can need at most eight successful decodes,
// including FEC/PLC. Bound attempts independently of the queue depth.
const MAX_DECODE_ATTEMPTS_PER_TICK: usize = FRAME / 120;
const MAX_QUEUE: usize = 15;
// Packet count bounds memory, not time: six 60 ms packets can arrive in
// one delayed batch. Do not let that one member trail the live room.
const MAX_QUEUE_SAMPLES: usize = MAX_QUEUE * FRAME;
// The packet count only bounds delay for continuous 20 ms traffic. A lone
// prebuffer packet could otherwise survive an arbitrarily long speech gap.
const MAX_PLAYOUT_AGE: Duration = Duration::from_millis(MAX_QUEUE as u64 * 20);
const KEEP_AFTER_SKIP: usize = 4;
const MAX_CONCEAL: u32 = 5;
const MAX_SPEAKERS: usize = 64;
const TALKING_LEVEL: f32 = 0.012;
// Preserve the existing 15 nominal 20 ms frame hangover without relying on
// callbacks to keep arriving. Local capture uses the same hold duration.
pub(crate) const TALKING_HOLD: Duration = Duration::from_millis(300);
fn sane_gain(g: f32) -> f32 {
    if g.is_finite() {
        g.clamp(0.0, 4.0)
    } else {
        0.0
    }
}

struct QueuedPacket {
    arrived: Instant,
    payload: Vec<u8>,
    // Scheduling hint only. The real decoder still decides whether PCM exists.
    playout_samples: usize,
    long_candidate: bool,
}

struct Speaker {
    decoder: Option<Decoder>,
    // Same stream only. Prepare storage on admitted ingress; retain it
    // freshly reset across mute, silence and predictor discontinuities.
    // An inactive allocation is never authority to start playout.
    prepared_decoder: Option<Decoder>,
    queue: BTreeMap<u64, QueuedPacket>,
    last_mix: Option<Instant>,
    // Arrival of the real packet backing the current tail/predictor. Pulling
    // another 20 ms (or generating PLC) must not extend that packet's life.
    source_arrived: Option<Instant>,
    // Playout estimate. On an empty queue PLC can run ahead of the sender.
    next: Option<u64>,
    // Last sequence attempted as empty-queue PLC, without evidence that
    // the sender consumed that sequence (e.g. PTT silence). A real packet
    // at or before it needs a fresh predictor, not a second decode against
    // a predictor that already advanced past that packet.
    speculative_through: Option<u64>,
    // Only observed packets and gaps confirmed by a later packet are final.
    // Keep this floor across idle, mute and other cuts to reject late replay.
    played_through: Option<u64>,
    decoded: VecDeque<f32>,
    concealed: u32,
    gain: f32,
    applied_gain: f32,
    // Only a frame actually mixed at audible level may refresh this clock.
    last_audible_mix: Option<Instant>,
}
impl Speaker {
    fn new(gain: f32) -> Self {
        Self {
            decoder: None,
            prepared_decoder: None,
            queue: BTreeMap::new(),
            last_mix: None,
            source_arrived: None,
            next: None,
            speculative_through: None,
            played_through: None,
            decoded: VecDeque::new(),
            concealed: 0,
            gain: sane_gain(gain),
            applied_gain: sane_gain(gain),
            last_audible_mix: None,
        }
    }
    fn clear_decode_state(&mut self) {
        self.decoded.clear();
        self.concealed = 0;
        self.speculative_through = None;
        self.applied_gain = 0.0;
        if let Some(mut decoder) = self.decoder.take() {
            // No predictor or sample from the retired segment may stay
            // eligible for mixing. Reinitialize in place, not create/destroy
            // another native decoder on this output tick.
            if decoder.reset() {
                self.prepared_decoder = Some(decoder);
            } else {
                tracing::debug!("voice: decoder reset failed");
            }
        }
        self.last_mix = None;
        self.source_arrived = None;
    }
    fn reset_decoder(&mut self) -> bool {
        self.clear_decode_state();
        self.decoder = self.prepared_decoder.take();
        if self.decoder.is_none() {
            // Allocation failure at ingress (or the in-place reset failed).
            // Stay silent and preserve the existing fail-closed sequence
            // retirement. A later admitted packet may prepare storage again.
            self.discard_queue();
            self.next = None;
            return false;
        }
        true
    }
    fn retire_sequence(&mut self, seq: u64) {
        self.played_through = Some(self.played_through.map_or(seq, |prior| prior.max(seq)));
    }
    fn discard_queue(&mut self) {
        if let Some((&last, _)) = self.queue.last_key_value() {
            self.retire_sequence(last);
        }
        self.queue.clear();
    }
    // A transport poll started before this same stream's mute/zero-gain
    // cut can return after it reopens. That exact old sequence is irrevocable,
    // but a later fresh queue suffix must not be discarded with it. Never
    // apply this to a replacement stream (ReceivePolicy proves continuity).
    fn retire_delayed(&mut self, seq: u64) {
        if self.played_through.is_some_and(|last| seq <= last) { return; }
        while self.queue.first_key_value().is_some_and(|(&first, _)| first <= seq) {
            self.queue.pop_first();
        }
        self.retire_sequence(seq);
        self.next = None;
        self.last_audible_mix = None;
        self.clear_decode_state();
    }
    fn clear_pending_audio(&mut self) {
        self.discard_queue();
        self.next = None;
        self.last_audible_mix = None;
        self.clear_decode_state();
    }
    fn set_gain(&mut self, gain: f32) {
        if (self.gain == 0.0) != (gain == 0.0) {
            self.clear_pending_audio();
        }
        self.gain = gain;
    }
    fn push(&mut self, seq: u64, p: &[u8], arrived: Instant) {
        if p.is_empty()
            || p.len() > MAX_PACKET_BYTES
            || seq == u64::MAX
            || self.played_through.is_some_and(|last| seq <= last)
            || self.queue.contains_key(&seq)
        {
            return;
        }
        if self.decoder.is_none() && self.prepared_decoder.is_none() {
            match Decoder::new() {
                Ok(d) => self.prepared_decoder = Some(d),
                Err(e) => tracing::debug!("voice: prepare decoder: {e}"),
            }
        }
        // Cache the bounded duration hint at admitted ingress, never on
        // every output tick. Readiness still requires a successful decode.
        let playout_samples = packet_sample_count(p).unwrap_or(FRAME);
        let long_candidate = playout_samples >= SINGLE_PACKET_PREBUFFER;
        self.queue.insert(
            seq,
            QueuedPacket {
                arrived,
                payload: p.to_vec(),
                playout_samples,
                long_candidate,
            },
        );
        if (self.queue.len() >= PREBUFFER || long_candidate)
            && self.decoded.capacity() < DECODE_CAPACITY
        {
            // Keep the reservation on ingress; a lone short packet or an
            // already discarded stream still has no need for PCM storage.
            self.decoded.reserve_exact(DECODE_CAPACITY - self.decoded.len());
        }
        // Sum only on a bounded, potentially over-budget queue. Reorders
        // and duplicates never consume a second reservation for the same seq.
        if self.queue.len() > MAX_QUEUE
            || (self.queue.len() > MAX_QUEUE_SAMPLES / MAX_DECODED
                && self.queue.values().map(|p| p.playout_samples).sum::<usize>() > MAX_QUEUE_SAMPLES)
        {
            self.skip_backlog(None);
        }
    }
    fn expire_playout(&mut self, now: Instant) {
        let expired = |at| now.saturating_duration_since(at) >= MAX_PLAYOUT_AGE;
        // Arrival order may differ from sequence order. Retire through the
        // last expired sequence so neither a late duplicate nor FEC across
        // the cut can resurrect it. The scan is bounded by MAX_QUEUE.
        let stale = self.queue.iter().rev().find_map(|(&seq, packet)| {
            expired(packet.arrived).then_some(seq)
        });
        if stale.is_some() || self.last_mix.is_some_and(expired) {
            self.skip_backlog(stale);
        } else if self.source_arrived.is_some_and(expired) {
            // Regular pulls, but this long packet/PLC has reached its original
            // cutoff. Clear its tail/predictor without pruning fresh arrivals.
            self.clear_decode_state();
            self.next = None;
            self.last_audible_mix = None;
        }
    }
    // Retire PCM and predictor immediately. Rebuild only on a real pull,
    // never repeatedly during an ingress burst with stalled output.
    fn skip_backlog(&mut self, stale: Option<u64>) {
        // Prefer the newest contiguous segment by sequence, not arrival
        // order. Keep the existing fallback if just one packet lies on the
        // new side of the first gap; Opus duration is only a hint. Never retain
        // an expired prefix just to satisfy that minimum.
        let mut keep = 0;
        let mut samples = 0;
        let mut newer = None;
        let mut contiguous = true;
        let mut skipped_through = None;
        for (&seq, p) in self.queue.iter().rev().take(KEEP_AFTER_SKIP) {
            if stale.is_some_and(|last| seq <= last) {
                break;
            }
            if contiguous && newer.is_some_and(|n| seq.checked_add(1) != Some(n)) {
                if keep >= PREBUFFER {
                    // Do not make the first pull play an older segment plus
                    // PLC across this intentionally skipped gap; late packets
                    // in the gap cannot reopen the retired prefix either.
                    skipped_through = newer.and_then(|n: u64| n.checked_sub(1));
                    break;
                }
                contiguous = false;
            }
            // Aim for four ordinary ticks, but keep a playable prebuffer
            // for variable lengths (at most 2 * 120 ms).
            if keep >= PREBUFFER && samples + p.playout_samples > KEEP_AFTER_SKIP * FRAME {
                break;
            }
            samples += p.playout_samples;
            keep += 1;
            newer = Some(seq);
        }
        while self.queue.len() > keep {
            if let Some((seq, _)) = self.queue.pop_first() {
                self.retire_sequence(seq);
            }
        }
        if let Some(last) = skipped_through {
            self.retire_sequence(last);
        }
        self.next = None;
        self.last_audible_mix = None;
        self.clear_decode_state();
    }
    fn advance(&mut self, seq: u64) {
        self.retire_sequence(seq);
        self.next = seq.checked_add(1).filter(|n| *n != u64::MAX);
    }
    fn decode_next(&mut self, pcm: &mut [f32; MAX_DECODED]) -> bool {
        let single_packet_start = self.next.is_none() && self.queue.len() == 1;
        let mut next = match self.next {
            Some(n) => n,
            None => {
                let Some((&first, packet)) = self.queue.first_key_value() else {
                    return false;
                };
                if self.queue.len() < PREBUFFER && !packet.long_candidate {
                    return false;
                }
                if !self.reset_decoder() {
                    return false;
                }
                self.next = Some(first);
                first
            }
        };
        // Bound both contiguous loss and a hostile or long sequence jump.
        if let Some(&first) = self.queue.keys().next() {
            if self.speculative_through.is_some_and(|last| first <= last) {
                // PTT silence need not consume any sequence numbers. Keep the
                // admitted real packet, but never decode it using the predictor
                // after PLC for that same sequence (including at the seq cap).
                // Let a valid short tail finish before resetting just this peer.
                if !self.decoded.is_empty() {
                    return false;
                }
                if !self.reset_decoder() {
                    return false;
                }
                next = first;
                self.next = Some(first);
            }
            if first > next
                && (first - next > u64::from(MAX_CONCEAL) || self.concealed >= MAX_CONCEAL)
            {
                // A predictor reset clears decoded PCM. Finish this speaker's
                // valid short tail now and start the new segment next tick.
                if !self.decoded.is_empty() {
                    return false;
                }
                self.played_through = first.checked_sub(1);
                if !self.reset_decoder() {
                    return false;
                }
                next = first;
                self.next = Some(first);
            }
        } else if self.concealed >= MAX_CONCEAL {
            self.next = None;
            self.clear_decode_state();
            return false;
        }
        let Some(decoder) = self.decoder.as_mut() else {
            return false;
        };
        let confirmed = !self.queue.is_empty();
        let (n, arrived) = if let Some(packet) = self.queue.get_mut(&next) {
            self.concealed = 0;
            let decoded = decoder.decode(&packet.payload, pcm);
            if single_packet_start
                && !matches!(&decoded, Ok(n) if (SINGLE_PACKET_PREBUFFER..=MAX_DECODED).contains(n))
            {
                // A failed lone trial must not start PLC or advance the
                // cursor. Keep the original arrival and normal two-packet
                // fallback; don't retry the lone trial on every pull.
                if let Err(e) = decoded {
                    tracing::debug!("voice: {e}");
                }
                packet.long_candidate = false;
                packet.playout_samples = FRAME;
                self.next = None;
                self.clear_decode_state();
                return false;
            }
            // A failed lone trial updates the existing entry in place;
            // removing/reinserting it could allocate a tree node on Pull.
            let arrived = packet.arrived;
            self.queue.remove(&next);
            (decoded, Some(arrived))
        } else {
            self.concealed += 1;
            match next.checked_add(1).and_then(|n| self.queue.get(&n)) {
                Some(after) => (decoder.recover(&after.payload, pcm), Some(after.arrived)),
                None => (decoder.conceal(pcm), None),
            }
        };
        if confirmed {
            // Includes FEC/PLC for a known gap. Never accept its late original.
            self.advance(next);
            self.speculative_through = None;
        } else {
            // Speculation advances playout only. MAX is a reserved sequence.
            self.speculative_through = Some(next);
            self.next = Some(next.saturating_add(1).min(u64::MAX - 1));
        }
        match n {
            Ok(n) if n > 0 && n <= MAX_DECODED => {
                if let Some(at) = arrived {
                    self.source_arrived = Some(at);
                }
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
    fn mix_into(
        &mut self,
        out: &mut [f32],
        pcm: &mut [f32; MAX_DECODED],
        master_from: f32,
        master_to: f32,
    ) -> bool {
        // A malformed or short packet cannot exhaust this tick or another
        // speaker's independent allowance.
        for _ in 0..MAX_DECODE_ATTEMPTS_PER_TICK {
            if self.decoded.len() >= FRAME {
                break;
            }
            // Real short PCM already belongs to this playout tick. An empty
            // queue here does not prove the next sequence is lost: a whole
            // PLC frame would advance its cursor early and spill into the
            // next tick. Leave the cursor and predictor for the next pull.
            if !self.decoded.is_empty() && (self.queue.is_empty() || self.next.is_none()) {
                break;
            }
            if !self.decode_next(pcm) {
                break;
            }
        }
        let samples = self.decoded.len().min(FRAME);
        let short_tail = samples < FRAME;
        if samples == 0 {
            // This tick really contributed silence (e.g. a damaged packet
            // with a still-live predictor). Do not jump from an old full
            // gain on the first sample that recovers. Do not advance another
            // speaker, discard a fresh queue or change the sequence floor.
            self.applied_gain = 0.0;
            return false;
        }
        // The missing tail contributes zero only for this speaker. Ease the
        // last 1 ms into that silence without touching other contributions.
        let fade = samples.min(FRAME / 20);
        let mut power = 0.0;
        for (i, slot) in out.iter_mut().take(samples).enumerate() {
            let sample = self.decoded.pop_front().unwrap_or(0.0);
            let s = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
            let tail_gain = if short_tail {
                (samples - 1 - i).min(fade) as f32 / fade as f32
            } else {
                1.0
            };
            let contribution = s * tail_gain * frame_gain(self.applied_gain, self.gain, i);
            *slot += contribution;
            // Measure this speaker after both ramps, without changing the
            // sum/master/clip order of the returned playback frame.
            let audible = contribution * frame_gain(master_from, master_to, i);
            power += audible * audible;
        }
        self.applied_gain = if short_tail { 0.0 } else { self.gain };
        (power / FRAME as f32).sqrt() > TALKING_LEVEL
    }
}

/// Per-stream ID (SSRC), not user or account ID.
#[derive(Default)]
pub struct Mixer {
    speakers: HashMap<u32, Speaker>,
    gains: HashMap<u32, f32>,
    // Only tracked edits on an admitted stream allocate a witness. Mixer cuts
    // retire the original witness even if identical values reappear later.
    control_leases: HashMap<u32, Arc<()>>,
    muted: HashSet<u32>,
    master: f32,
    applied_master: f32,
    deaf: bool,
}
impl Mixer {
    pub fn new(master: f32) -> Self {
        Self {
            master: sane_gain(master),
            applied_master: sane_gain(master),
            ..Default::default()
        }
    }
    pub fn push(&mut self, ssrc: u32, seq: u64, payload: &[u8]) {
        self.push_or_discard(ssrc, seq, payload, Some(Instant::now()));
    }

    /// Retire a packet observed in a discontinuous receive batch without
    /// queuing or decoding it. The caller must first clear pending audio and
    /// establish the packet's exact current stream identity.
    pub(crate) fn discard_received_packet(&mut self, ssrc: u32, seq: u64, payload: &[u8]) {
        self.push_or_discard(ssrc, seq, payload, None);
    }

    /// Retire only the prefix of a proven continuous stream when an old
    /// policy-stamped packet comes back after its personal cut. Unlike a
    /// global output/loss boundary, fresh packets from other members (and
    /// this member's strictly newer suffix) survive.
    pub(crate) fn retire_delayed_packet(&mut self, ssrc: u32, seq: u64, payload: &[u8]) {
        if payload.is_empty() || payload.len() > MAX_PACKET_BYTES || seq == u64::MAX { return; }
        if let Some(speaker) = self.packet_speaker(ssrc) { speaker.retire_delayed(seq); }
    }

    fn packet_speaker(&mut self, ssrc: u32) -> Option<&mut Speaker> {
        if !self.speakers.contains_key(&ssrc) {
            if self.speakers.len() >= MAX_SPEAKERS { return None; }
            self.speakers.insert(ssrc, Speaker::new(self.gains.get(&ssrc).copied().unwrap_or(1.0)));
        }
        self.speakers.get_mut(&ssrc)
    }

    fn push_or_discard(&mut self, ssrc: u32, seq: u64, payload: &[u8], arrived: Option<Instant>) {
        if payload.is_empty() || payload.len() > MAX_PACKET_BYTES || seq == u64::MAX {
            return;
        }
        let audible = !self.deaf && self.master > 0.0 && !self.muted.contains(&ssrc);
        if let Some(s) = self.packet_speaker(ssrc) {
            if let Some(at) = arrived && audible && s.gain > 0.0
            {
                s.push(seq, payload, at);
            } else {
                // Keep only the replay watermark while inaudible. Even if
                // output callbacks stop, no packets or predictor tail survive
                // a later unmute. Ingress authority remains with ReceivePolicy.
                s.retire_sequence(seq);
            }
        }
    }
    pub fn set_gain(&mut self, ssrc: u32, gain: f32) {
        let g = sane_gain(gain);
        if self.gains.get(&ssrc) != Some(&g) { self.control_leases.remove(&ssrc); }
        if self.gains.contains_key(&ssrc) || self.gains.len() < MAX_SPEAKERS {
            self.gains.insert(ssrc, g);
        }
        if let Some(s) = self.speakers.get_mut(&ssrc) {
            s.set_gain(g);
        }
    }
    /// Installed per-stream controls consumed by pull, not a desired roster.
    /// A member that has not spoken yet still owns its configured gain; once
    /// present, its Speaker must agree with the first-packet setting.
    pub(crate) fn member_controls(&self, ssrc: u32) -> Option<(f32, bool)> {
        let gain = *self.gains.get(&ssrc)?;
        self.speakers.get(&ssrc).is_none_or(|speaker| speaker.gain == gain)
            .then_some((gain, self.muted.contains(&ssrc)))
    }
    pub(crate) fn bind_member_controls(&mut self, ssrc: u32) -> Weak<()> {
        let token = Arc::new(());
        let lease = Arc::downgrade(&token);
        self.control_leases.insert(ssrc, token);
        lease
    }
    pub(crate) fn owns_member_controls(&self, ssrc: u32, lease: &Weak<()>) -> Option<bool> {
        self.control_leases.get(&ssrc).map(|held| lease.ptr_eq(&Arc::downgrade(held)))
    }
    pub fn set_muted(&mut self, ssrc: u32, muted: bool) {
        let changed = if !muted {
            self.muted.remove(&ssrc)
        } else if self.muted.len() < MAX_SPEAKERS {
            self.muted.insert(ssrc)
        } else {
            false
        };
        if changed {
            self.control_leases.remove(&ssrc);
            if let Some(s) = self.speakers.get_mut(&ssrc) {
                s.clear_pending_audio();
            }
        }
    }
    /// A recovered transport must not play queued samples from before loss.
    pub fn clear_received_audio(&mut self) {
        self.control_leases.clear();
        for speaker in self.speakers.values_mut() { speaker.clear_pending_audio(); }
    }
    pub(crate) fn silenced(&self) -> bool {
        self.deaf || self.master == 0.0
    }
    pub fn set_master(&mut self, gain: f32) {
        let gain = sane_gain(gain);
        if (self.master == 0.0) != (gain == 0.0) {
            self.clear_received_audio();
            self.applied_master = 0.0;
        }
        self.master = gain;
    }
    pub fn set_deaf(&mut self, deaf: bool) {
        if self.deaf != deaf {
            self.clear_received_audio();
            self.applied_master = 0.0;
            self.deaf = deaf;
        }
    }
    /// Drop departed session SSRCs. Caller still gates expected ingress.
    pub fn retain(&mut self, ssrcs: &[u32]) {
        self.speakers.retain(|id, _| ssrcs.contains(id));
        self.gains.retain(|id, _| ssrcs.contains(id));
        self.control_leases.retain(|id, _| ssrcs.contains(id));
        self.muted.retain(|id| ssrcs.contains(id));
    }
    /// One exact output callback returned silence without consuming a frame.
    /// Ramp the aggregate from that actual silence on its next owned pull,
    /// preserving per-speaker gain, decoder, queue and replay ownership.
    pub(crate) fn resume_after_output_gap(&mut self) {
        self.applied_master = 0.0;
    }

    /// Exact playback frame; incompatible backend shape is silent without advancing.
    pub fn pull(&mut self, out: &mut [f32]) {
        self.pull_at(out, Instant::now());
    }
    pub(crate) fn pull_at(&mut self, out: &mut [f32], now: Instant) {
        out.fill(0.0);
        if out.len() != FRAME {
            return;
        }
        if self.deaf || self.master == 0.0 {
            return;
        }
        // Reuse one scratch frame for the entire tick. Each decode copies
        // only the samples that the codec reports writing into this buffer.
        let mut pcm = [0.0; MAX_DECODED];
        for (id, s) in &mut self.speakers {
            if !self.muted.contains(id) && s.gain > 0.0 {
                s.expire_playout(now);
                if s.mix_into(out, &mut pcm, self.applied_master, self.master) {
                    s.last_audible_mix = Some(now);
                }
                s.last_mix = s.decoder.is_some().then_some(now);
            }
        }
        for (i, s) in out.iter_mut().enumerate() {
            *s = soft_clip(*s * frame_gain(self.applied_master, self.master, i));
        }
        self.applied_master = self.master;
    }
    pub fn talking(&self) -> Vec<u32> {
        self.talking_at(Instant::now())
    }

    pub(crate) fn talking_at(&self, now: Instant) -> Vec<u32> {
        // A status poll must not touch the jitter buffer or sequence floor.
        let mut v: Vec<_> = self
            .speakers
            .iter()
            .filter(|(_, s)| {
                s.last_audible_mix
                    .and_then(|at| now.checked_duration_since(at))
                    .is_some_and(|age| age < TALKING_HOLD)
            })
            .map(|(id, _)| *id)
            .collect();
        v.sort_unstable();
        v
    }
}
// One 20ms frame for an ordinary gain change; zero/mute is immediate and
// retires audio, never a ramp that can leak a withdrawn speaker.
fn frame_gain(from: f32, to: f32, index: usize) -> f32 {
    from + (to - from) * ((index + 1) as f32 / FRAME as f32)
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
    fn w52_delayed_person_cut_retires_only_its_prefix_and_tail() {
        let p = packets(5);
        let mut mix = Mixer::new(1.0);
        let at = Instant::now();
        // Real bounded queue plus a numeric already-decoded short tail.
        let mut a = Speaker::new(1.0);
        a.decoded.extend([0.4; FRAME / 2]);
        a.played_through = Some(10);
        a.next = Some(11);
        a.last_audible_mix = Some(at);
        for seq in [11, 12, 13, 14] { a.push(seq, &p[0], at); }
        mix.speakers.insert(7, a);
        let mut b = Speaker::new(1.0);
        b.decoded.extend([0.125; FRAME]);
        b.last_audible_mix = Some(at);
        mix.speakers.insert(8, b);
        mix.retire_delayed_packet(7, 12, &p[1]);
        let a = &mix.speakers[&7];
        assert_eq!(a.played_through, Some(12));
        assert_eq!(a.queue.keys().copied().collect::<Vec<_>>(), [13, 14]);
        assert!(a.decoded.is_empty() && a.decoder.is_none() && a.next.is_none());
        assert!(a.last_audible_mix.is_none());
        assert_eq!(mix.speakers[&8].decoded.len(), FRAME);
        assert_eq!(mix.talking_at(at), [8]);
        // Duplicate old receipt cannot retire a subsequently-confirmed tail.
        mix.speakers.get_mut(&7).unwrap().decoded.extend([0.25; FRAME / 2]);
        mix.speakers.get_mut(&7).unwrap().played_through = Some(13);
        mix.retire_delayed_packet(7, 12, &p[0]);
        assert_eq!(mix.speakers[&7].decoded.len(), FRAME / 2);
        // Cut again; leave B's complete numeric frame untouched while A is
        // idle, absent or muted for far longer than its PLC allowance.
        mix.retire_delayed_packet(7, 14, &p[1]);
        for tick in 0..(MAX_CONCEAL + 20) {
            if tick != 0 { mix.speakers.get_mut(&8).unwrap().decoded.extend([0.125; FRAME]); }
            let mut out = [0.0; FRAME];
            mix.pull_at(&mut out, at + Duration::from_millis(u64::from(tick) * 20));
            assert_eq!(out, [0.125; FRAME]);
        }
        mix.set_muted(7, true);
        mix.push(7, 15, &p[0]);
        mix.set_muted(7, false);
        mix.push(7, 15, &p[0]); // exact muted receipt cannot return
        assert!(mix.speakers[&7].queue.is_empty());
        mix.retain(&[8]);
        assert!(!mix.speakers.contains_key(&7));
        mix.push(7, 1, &p[2]); // same numeric SSRC under new admitted incarnation
        assert_eq!(mix.speakers[&7].queue.keys().copied().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn w52_ptt_resume_keeps_first_real_packets_after_empty_queue_concealment() {
        let p = packets(4);
        for pause in [1, MAX_CONCEAL, MAX_CONCEAL + 1, MAX_CONCEAL + 15] {
            let mut m = Mixer::new(1.0);
            m.push(7, 10, &p[0]);
            m.push(7, 11, &p[1]);
            pull(&mut m);
            pull(&mut m);
            for _ in 0..pause {
                pull(&mut m);
            }
            assert_eq!(m.speakers[&7].played_through, Some(11));
            m.push(7, 11, &p[1]);
            m.push(7, 13, &p[3]);
            m.push(7, 12, &p[2]);
            assert_eq!(m.speakers[&7].queue.len(), 2);
            for seq in [12, 13] {
                assert!(rms(&pull(&mut m)) > 0.0);
                assert_eq!(m.speakers[&7].played_through, Some(seq));
                assert_eq!(m.speakers[&7].concealed, 0);
            }
        }
    }

    #[test]
    fn m29d_empty_plc_rewind_uses_a_fresh_predictor_even_at_sequence_cap() {
        let p = packets(4);
        let at = Instant::now();
        let render = |mixer: &mut Mixer, tick| {
            let mut out = [0.0; FRAME];
            mixer.pull_at(&mut out, at + Duration::from_millis(20) * tick);
            out
        };
        let mut reference = Mixer::new(1.0);
        reference.push_or_discard(7, 1, &p[2], Some(at));
        reference.push_or_discard(7, 2, &p[3], Some(at));
        let expected = render(&mut reference, 0);
        assert!(rms(&expected) > 0.0);
        for first in [9, u64::MAX - 3] {
            let mut m = Mixer::new(1.0);
            m.push_or_discard(7, first, &p[0], Some(at));
            m.push_or_discard(7, first + 1, &p[1], Some(at));
            render(&mut m, 0);
            render(&mut m, 1);
            render(&mut m, 2); // Empty-queue PLC must not retire the real seq.
            let resumed = first + 2;
            assert_eq!(m.speakers[&7].speculative_through, Some(resumed));
            assert_eq!(m.speakers[&7].played_through, Some(first + 1));
            m.push_or_discard(7, first + 1, &p[1], Some(at)); // retired duplicate
            m.push_or_discard(7, resumed, &p[2], Some(at));
            assert_eq!(m.speakers[&7].queue.len(), 1);
            assert_eq!(render(&mut m, 3), expected);
            assert_eq!(m.speakers[&7].played_through, Some(resumed));
            assert_eq!(m.speakers[&7].speculative_through, None);
        }
    }

    #[test]
    fn m29d_short_packet_budget_keeps_peer_long_tail_independent_and_limited() {
        let short = fixture_opus_sequence([FRAME / 8; 9]);
        let [long] = fixture_opus_sequence([FRAME * 2]);
        let at = Instant::now();
        let render = |mixer: &mut Mixer, tick| {
            let mut out = [0.0; FRAME];
            mixer.pull_at(&mut out, at + Duration::from_millis(20) * tick);
            out
        };
        let mut m = Mixer::new(4.0);
        let mut b_only = Mixer::new(4.0);
        m.set_gain(7, 4.0);
        for mixer in [&mut m, &mut b_only] {
            mixer.set_gain(8, 4.0);
            mixer.push_or_discard(8, 100, &long, Some(at));
        }
        for (seq, packet) in short.iter().enumerate() {
            assert_eq!(packet_sample_count(packet), Some(FRAME / 8));
            m.push_or_discard(7, seq as u64, packet, Some(at));
        }
        let actual = render(&mut m, 0);
        let first_peer = render(&mut b_only, 0);
        assert_ne!(actual, first_peer);
        assert!(actual.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
        assert_eq!(m.speakers[&7].played_through, Some(7));
        assert!(m.speakers[&7].queue.contains_key(&8));
        assert_eq!(m.speakers[&8].decoded.len(), FRAME);
        m.set_muted(7, true);
        assert_eq!(render(&mut m, 1), render(&mut b_only, 1));
        m.set_muted(7, false);
        m.push_or_discard(7, 8, &short[8], Some(at));
        assert!(m.speakers[&7].queue.is_empty(), "retired short packet replay");
        assert_eq!(render(&mut m, 2), render(&mut b_only, 2));
    }

    #[test]
    fn w52_speculation_at_sequence_limit_keeps_the_last_usable_short_packet() {
        let [first, short, second] = short_opus_sequence();
        let mut m = Mixer::new(1.0);
        m.push(7, u64::MAX - 3, &first);
        m.push(7, u64::MAX - 2, &second);
        pull(&mut m);
        pull(&mut m);
        for _ in 0..MAX_CONCEAL {
            pull(&mut m);
        }
        assert_eq!(m.speakers[&7].next, Some(u64::MAX - 1));
        assert_eq!(m.speakers[&7].played_through, Some(u64::MAX - 2));
        m.push(7, u64::MAX, &first);
        m.push(7, u64::MAX - 1, &short);
        let last = pull(&mut m);
        assert!(rms(&last[..FRAME / 2]) > 0.0);
        assert_eq!(last[FRAME / 2..], [0.0; FRAME / 2]);
        assert_eq!(m.speakers[&7].played_through, Some(u64::MAX - 1));
        assert_eq!(m.speakers[&7].next, None);
        m.push(7, u64::MAX - 1, &short);
        assert!(m.speakers[&7].queue.is_empty());
        assert_eq!(pull(&mut m), [0.0; FRAME]);
    }

    #[test]
    fn w52_empty_plc_counts_once_when_later_packets_confirm_a_gap() {
        let p = packets(5);
        let mut m = Mixer::new(1.0);
        m.push(7, 10, &p[0]);
        m.push(7, 11, &p[1]);
        pull(&mut m);
        pull(&mut m);
        pull(&mut m); // speculative 12
        m.push(7, 14, &p[4]);
        pull(&mut m); // recover 13 from 14, not a second 12
        assert_eq!(m.speakers[&7].played_through, Some(13));
        assert_eq!(m.speakers[&7].concealed, 2);
        m.push(7, 12, &p[2]);
        m.push(7, 13, &p[3]);
        assert_eq!(m.speakers[&7].queue.len(), 1);
        pull(&mut m);
        assert_eq!(m.speakers[&7].played_through, Some(14));
    }

    #[test]
    fn w52_short_pcm_precedes_discontinuous_restart_or_damaged_packet() {
        let [first, short, restart] = short_opus_sequence();
        for damaged in [false, true] {
            let mut m = Mixer::new(1.0);
            let mut reference = Mixer::new(1.0);
            for mix in [&mut m, &mut reference] {
                mix.push(7, 9, &first);
                mix.push(7, 10, &short);
                pull(mix);
                mix.speakers.insert(8, Speaker::new(1.0));
                mix.speakers.get_mut(&8).unwrap().decoded.extend([0.125; FRAME]);
            }
            if damaged {
                m.push(7, 11, &[0x03]); // Opus code 3 requires a frame count byte
            }
            m.push(7, 1000, &restart);
            let tail = pull(&mut reference);
            assert!(tail[..FRAME / 2].iter().any(|&v| v != 0.125));
            assert_eq!(pull(&mut m), tail);
            assert!(m.speakers[&7].queue.contains_key(&1000));
            assert!(rms(&pull(&mut m)) > 0.0);
            assert_eq!(m.speakers[&7].played_through, Some(1000));
        }
    }

    #[test]
    fn w52_remote_talking_decays_without_pulls_and_resumes_on_audible_playout() {
        let p = packets(6);
        let start = Instant::now();
        let mut m = Mixer::new(1.0);
        let mut out = [0.0; FRAME];
        for (seq, packet) in p[..4].iter().enumerate() {
            m.push_or_discard(7, seq as u64, packet, Some(start));
        }
        assert!(m.talking_at(start).is_empty(), "ingress alone is not speech");
        let audible_at = start + Duration::from_millis(40);
        for offset in [0, 20, 40] {
            m.pull_at(&mut out, start + Duration::from_millis(offset));
        }
        assert!(rms(&out) > TALKING_LEVEL);
        assert_eq!(m.speakers[&7].last_audible_mix, Some(audible_at));
        let deadline = audible_at + TALKING_HOLD;
        let just_before = deadline - Duration::from_millis(1);
        m.push_or_discard(7, 4, &p[4], Some(deadline - Duration::from_millis(20)));
        m.push_or_discard(7, 5, &p[5], Some(just_before));
        assert_eq!(m.talking_at(just_before), vec![7]);
        assert!(m.talking_at(deadline).is_empty());
        m.pull_at(&mut [1.0; FRAME - 1], deadline);
        assert!(m.talking_at(deadline + Duration::from_millis(1)).is_empty());
        assert_eq!(m.speakers[&7].played_through, Some(2));
        assert!(m.speakers[&7].queue.contains_key(&3));
        m.pull_at(&mut out, deadline);
        let resumed_at = deadline + Duration::from_millis(20);
        m.pull_at(&mut out, resumed_at);
        assert!(rms(&out) > TALKING_LEVEL);
        assert_eq!(m.speakers[&7].played_through, Some(5));
        assert_eq!(m.talking_at(resumed_at), vec![7]);
        assert!(m.talking_at(resumed_at + TALKING_HOLD).is_empty());
    }

    #[test]
    fn w52_remote_talking_uses_audible_per_stream_and_master_contribution() {
        let now = Instant::now();
        for (speaker_gain, master, expected) in [(1.0, 1.0, true), (0.01, 1.0, false), (1.0, 0.01, false)] {
            let mut m = Mixer::new(master);
            let mut s = Speaker::new(speaker_gain);
            s.decoded.extend([0.2; FRAME]);
            m.speakers.insert(7, s);
            let mut out = [0.0; FRAME];
            m.pull_at(&mut out, now);
            assert!(rms(&out) > 0.0);
            assert_eq!(m.talking_at(now).contains(&7), expected);
            if expected {
                m.set_muted(7, true);
                assert!(m.talking_at(now).is_empty());
                m.set_muted(7, false);
                assert!(m.talking_at(now).is_empty());
            }
        }
    }

    #[test]
    fn w52_single_long_opus_prebuffers_real_ticks_without_a_second_packet() {
        let start = Instant::now();
        for frames in [2, 3] {
            let [packet] = fixture_opus_sequence([FRAME * frames]);
            let mut decoded = [0.0; MAX_DECODED];
            assert_eq!(
                Decoder::new().unwrap().decode(&packet, &mut decoded).unwrap(),
                FRAME * frames
            );
            let mut m = Mixer::new(1.0);
            m.push_or_discard(7, 10, &packet, Some(start));
            let mut out = [0.0; FRAME];
            assert!(m.speakers[&7].decoded.capacity() >= DECODE_CAPACITY);
            for tick in 0..frames {
                m.pull_at(&mut out, start + Duration::from_millis(20 * tick as u64));
                assert!(rms(&out) > 0.0);
                let from = if tick == 0 { 0.0 } else { 1.0 };
                let expected: [f32; FRAME] = std::array::from_fn(|i| {
                    soft_clip(decoded[tick * FRAME + i] * frame_gain(from, 1.0, i))
                });
                assert_eq!(out, expected);
                let s = &m.speakers[&7];
                assert_eq!(s.source_arrived, Some(start));
                assert_eq!(s.played_through, Some(10));
                assert_eq!(s.next, Some(11));
                assert_eq!(s.concealed, 0);
                assert_eq!(s.decoded.len(), (frames - tick - 1) * FRAME);
            }
        }
    }

    #[test]
    fn w52_single_short_or_damaged_opus_cannot_start_from_a_duration_hint() {
        let [short] = fixture_opus_sequence([FRAME]);
        let start = Instant::now();
        // Use the same incomplete Opus packet already rejected by the mixer
        // fixtures. Neither it nor a real short packet may start alone.
        for packet in [short.as_slice(), &[0x03][..]] {
            let mut m = Mixer::new(1.0);
            m.push_or_discard(7, 10, packet, Some(start));
            assert_eq!(m.speakers[&7].decoded.capacity(), 0);
            assert!(!m.speakers[&7].queue[&10].long_candidate);
            let mut out = [1.0; FRAME];
            m.pull_at(&mut out, start);
            assert_eq!(out, [0.0; FRAME]);
            // Even a positive duration hint is not authority to emit PCM.
            m.speakers.get_mut(&7).unwrap().queue.get_mut(&10).unwrap().long_candidate = true;
            for offset in [20, 40] {
                m.pull_at(&mut out, start + Duration::from_millis(offset));
                let s = &m.speakers[&7];
                assert_eq!(out, [0.0; FRAME]);
                assert!(s.decoder.is_none() && s.next.is_none() && s.decoded.is_empty());
                assert!(s.played_through.is_none());
                assert!(!s.queue[&10].long_candidate);
                assert_eq!(s.queue[&10].arrived, start);
            }
        }
    }

    #[test]
    fn w52_single_long_opus_expires_and_departure_retires_its_tail() {
        let [packet] = fixture_opus_sequence([FRAME * 3]);
        let start = Instant::now();
        let deadline = start + MAX_PLAYOUT_AGE;
        let mut out = [1.0; FRAME];
        let mut stale = Mixer::new(1.0);
        stale.push_or_discard(7, 10, &packet, Some(start));
        stale.pull_at(&mut out, deadline);
        assert_eq!(out, [0.0; FRAME]);
        assert_eq!(stale.speakers[&7].played_through, Some(10));
        assert!(stale.speakers[&7].decoder.is_none());
        stale.push_or_discard(7, 10, &packet, Some(deadline));
        assert!(stale.speakers[&7].queue.is_empty());

        for cut in ["deadline", "leave", "mute"] {
            let mut m = Mixer::new(1.0);
            m.push_or_discard(7, 10, &packet, Some(start));
            m.pull_at(&mut out, deadline - Duration::from_millis(20));
            assert!(rms(&out) > 0.0);
            assert_eq!(m.speakers[&7].decoded.len(), FRAME * 2);
            match cut {
                "leave" => m.retain(&[]),
                "mute" => {
                    m.set_muted(7, true);
                    m.push_or_discard(7, 11, &packet, Some(deadline));
                    m.set_muted(7, false);
                    assert_eq!(m.speakers[&7].played_through, Some(11));
                }
                _ => {}
            }
            m.pull_at(&mut out, deadline);
            assert_eq!(out, [0.0; FRAME]);
            assert!(m.talking_at(deadline).is_empty());
            if cut == "leave" {
                assert!(!m.speakers.contains_key(&7));
            } else {
                let s = &m.speakers[&7];
                assert!(s.decoded.is_empty() && s.decoder.is_none());
            }
        }
    }

    #[test]
    fn w52_lone_prebuffer_expires_even_with_regular_pulls_and_duplicate_arrivals() {
        let p = packets(3);
        let mut m = Mixer::new(1.0);
        let start = Instant::now();
        let deadline = start + MAX_PLAYOUT_AGE;
        let mut out = [1.0; FRAME];
        m.push_or_discard(7, 10, &p[0], Some(start));
        for i in 0..MAX_QUEUE {
            m.pull_at(&mut out, start + Duration::from_millis(i as u64 * 20));
            assert_eq!(out, [0.0; FRAME]);
        }
        let before = deadline - Duration::from_millis(1);
        m.push_or_discard(7, 10, &p[0], Some(before));
        m.pull_at(&mut out, before);
        assert!(m.speakers[&7].queue.contains_key(&10));
        m.push_or_discard(7, 11, &p[1], Some(deadline));
        m.pull_at(&mut out, deadline);
        assert_eq!(out, [0.0; FRAME]);
        assert_eq!(m.speakers[&7].played_through, Some(10));
        m.push_or_discard(7, 10, &p[0], Some(deadline));
        m.push_or_discard(7, 12, &p[2], Some(deadline));
        assert_eq!(m.speakers[&7].queue.len(), 2);
        m.pull_at(&mut out, deadline);
        assert_eq!(m.speakers[&7].played_through, Some(11));
        assert!(rms(&out) > 0.0);
    }

    #[test]
    fn w52_stall_retires_reordered_prefix_but_preserves_fresh_speaker_and_gain() {
        let p = packets(5);
        let start = Instant::now();
        let now = start + Duration::from_secs(2);
        let mut m = Mixer::new(1.0);
        let mut reference = Mixer::new(1.0);
        m.push_or_discard(7, 11, &p[1], Some(start));
        m.push_or_discard(7, 10, &p[0], Some(now));
        m.push_or_discard(7, 12, &p[2], Some(now));
        for mix in [&mut m, &mut reference] {
            mix.set_gain(8, 0.5);
            mix.push_or_discard(8, 1, &p[3], Some(now));
            mix.push_or_discard(8, 2, &p[4], Some(now));
        }
        let mut out = [0.0; FRAME];
        let mut expected = [0.0; FRAME];
        m.pull_at(&mut out, now);
        reference.pull_at(&mut expected, now);
        assert!(rms(&expected) > 0.0);
        assert_eq!(out, expected);
        assert_eq!(m.speakers[&7].played_through, Some(11));
        assert!(m.speakers[&7].queue.contains_key(&12));
    }

    #[test]
    fn w52_long_packet_burst_catches_up_only_its_member_before_age_timeout() {
        let [long, ordinary] = fixture_opus_sequence([3 * FRAME, FRAME]);
        let now = Instant::now();
        let mut mix = Mixer::new(1.0);
        let mut fresh = Mixer::new(1.0);
        for m in [&mut mix, &mut fresh] {
            m.set_gain(7, 0.75);
            m.push_or_discard(8, 40, &ordinary, Some(now));
            m.push_or_discard(8, 41, &ordinary, Some(now));
        }
        // Five long packets hit exactly 300 ms. The early out-of-order seq
        // 14 triggers the cut, but it isn't newer than the retained 15.
        for seq in [10, 11, 12, 13, 15] {
            mix.push_or_discard(7, seq, &long, Some(now));
        }
        mix.push_or_discard(7, 15, &long, Some(now)); // not a sixth reservation
        assert_eq!(mix.speakers[&7].queue.len(), 5);
        assert_eq!(mix.speakers[&7].played_through, None);
        mix.push_or_discard(7, 14, &long, Some(now));
        assert_eq!(mix.speakers[&7].played_through, Some(13));
        assert_eq!(mix.speakers[&7].queue.keys().copied().collect::<Vec<_>>(), [14, 15]);
        assert!(mix.speakers[&7].decoder.is_none());
        assert!(mix.speakers[&7].decoded.is_empty());
        assert_eq!(mix.speakers[&8].queue.len(), 2);
        for seq in [13, 12] { mix.push_or_discard(7, seq, &long, Some(now)); }
        for seq in [14, 15] { fresh.push_or_discard(7, seq, &long, Some(now)); }
        let mut out = [0.0; FRAME];
        let mut expected = [0.0; FRAME];
        for tick in 0..6 {
            let at = now + Duration::from_millis(20 * tick);
            mix.pull_at(&mut out, at);
            fresh.pull_at(&mut expected, at);
            assert_eq!(out, expected);
            assert!(out.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        }
        assert_eq!(mix.speakers[&7].played_through, Some(15));
        mix.retain(&[8]);
        fresh.retain(&[8]);
        mix.pull_at(&mut out, now + Duration::from_millis(120));
        fresh.pull_at(&mut expected, now + Duration::from_millis(120));
        assert_eq!(out, expected);
    }

    #[test]
    fn w52_stalled_output_catches_up_below_queue_capacity() {
        let p = packets(10);
        let mut m = Mixer::new(1.0);
        let start = Instant::now();
        let mut out = [0.0; FRAME];
        m.push_or_discard(7, 0, &p[0], Some(start));
        m.push_or_discard(7, 1, &p[1], Some(start));
        m.pull_at(&mut out, start);
        let now = start + MAX_PLAYOUT_AGE;
        let mut fresh = Mixer::new(1.0);
        let first = p.len() - KEEP_AFTER_SKIP;
        for (i, packet) in p.iter().enumerate().skip(2) {
            m.push_or_discard(7, i as u64, packet, Some(now));
            if i >= first {
                fresh.push_or_discard(7, i as u64, packet, Some(now));
            }
        }
        let mut reference = [0.0; FRAME];
        m.pull_at(&mut out, now);
        fresh.pull_at(&mut reference, now);
        assert_eq!(m.speakers[&7].played_through, Some(first as u64));
        assert!(rms(&reference) > 0.0);
        assert_eq!(out, reference);
    }

    #[test]
    fn w52_playout_stereo_regular_pulls_do_not_renew_long_packet_or_plc() {
        let start = Instant::now();
        let deadline = start + MAX_PLAYOUT_AGE;
        let tick = Duration::from_millis(20);
        let mut out = [0.0; FRAME];
        let mut expected = [0.0; FRAME];
        // Case 1 has only the predictor left; case 2 has another 40 ms of
        // decoded PCM. Neither may play once its real packet has expired.
        for length in [FRAME, FRAME * 3] {
            let [first, last, fresh] = fixture_opus_sequence([FRAME, length, FRAME]);
            let mut m = Mixer::new(1.0);
            m.set_gain(7, 0.5);
            m.push_or_discard(7, 9, &first, Some(start));
            assert_eq!(m.speakers[&7].decoded.capacity(), 0);
            m.push_or_discard(7, 10, &last, Some(start));
            let capacity = m.speakers[&7].decoded.capacity();
            assert!(capacity >= DECODE_CAPACITY);
            m.pull_at(&mut out, deadline - tick * 2);
            m.pull_at(&mut out, deadline - tick);
            assert!(rms(&out) > 0.0);
            assert_eq!(m.speakers[&7].decoded.len(), length - FRAME);
            let mut reference = Mixer::new(1.0);
            for mix in [&mut m, &mut reference] {
                mix.set_gain(8, 0.375);
                mix.push_or_discard(8, 1, &first, Some(deadline));
                mix.push_or_discard(8, 2, &fresh, Some(deadline));
            }
            m.pull_at(&mut out, deadline);
            reference.pull_at(&mut expected, deadline);
            assert!(rms(&expected) > 0.0);
            assert_eq!(out, expected, "a stale speaker must not alter its fresh peer");
            let s = &m.speakers[&7];
            assert_eq!(s.played_through, Some(10));
            assert!(s.decoded.is_empty() && s.decoder.is_none());
            assert_eq!(s.decoded.capacity(), capacity);
            assert_eq!(s.gain, 0.5);
            m.push_or_discard(7, 10, &last, Some(deadline));
            assert!(m.speakers[&7].queue.is_empty());
            m.set_muted(7, true);
            m.push_or_discard(7, 11, &fresh, Some(deadline));
            m.set_muted(7, false);
            assert!(m.speakers[&7].queue.is_empty());
            assert_eq!(m.speakers[&7].played_through, Some(11));
            assert_eq!(m.speakers[&7].decoded.capacity(), capacity);
        }
    }

    #[test]
    fn w52_stall_without_queued_packets_retires_decoded_tail_and_predictor() {
        let mut m = Mixer::new(1.0);
        let next = prime_short_pcm(&mut m);
        let now = m.speakers[&7].last_mix.unwrap() + MAX_PLAYOUT_AGE;
        let mut out = [1.0; FRAME];
        m.pull_at(&mut out, now);
        let s = &m.speakers[&7];
        assert_eq!(out, [0.0; FRAME]);
        assert!(s.decoder.is_none() && s.decoded.is_empty() && s.next.is_none());
        assert_eq!(s.played_through, Some(10));
        assert!(m.talking().is_empty());
        m.push_or_discard(7, 11, &next, Some(now));
        m.pull_at(&mut out, now);
        assert_eq!(out, [0.0; FRAME]);
        assert!(m.speakers[&7].queue.contains_key(&11));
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
        let start = Instant::now();
        let tick = Duration::from_millis(20);
        let mut out = [0.0; FRAME];
        for i in 0..=MAX_CONCEAL {
            m.pull_at(&mut out, start + tick * i);
        }
        assert_eq!(m.speakers[&1].next, None);
        assert!(m.talking_at(start + tick * MAX_CONCEAL + TALKING_HOLD).is_empty());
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

    // One short numeric pulse, never a microphone, file or external recording.
    fn pulse_packet() -> Vec<u8> {
        let mut e = Encoder::new().unwrap();
        let mut frame = [0.0; FRAME];
        frame[100..180].fill(0.2);
        let mut packet = [0; 500];
        let n = e.encode(&frame, &mut packet).unwrap();
        packet[..n].to_vec()
    }

    #[test]
    fn m27e_departed_full_roster_frees_slots_and_rejoined_ssrc_starts_fresh() {
        let p = packets(4);
        let at = Instant::now();
        let mut m = Mixer::new(1.0);
        let mut peer_only = Mixer::new(1.0);
        for id in 1..=MAX_SPEAKERS as u32 {
            m.push_or_discard(id, 900, &p[0], Some(at));
            m.push_or_discard(id, 901, &p[1], Some(at));
        }
        assert_eq!(m.speakers.len(), MAX_SPEAKERS);
        m.set_gain(1, 0.5);
        m.set_muted(3, true);
        m.set_gain(2, 0.75);
        let retired_controls = m.bind_member_controls(1);
        let peer_controls = m.bind_member_controls(2);
        let old = m.speakers.get_mut(&1).unwrap();
        old.decoded.extend([0.25; FRAME / 2]);
        old.played_through = Some(899);
        old.next = Some(900);
        old.last_audible_mix = Some(at);
        for seq in [900, 901] {
            peer_only.push_or_discard(2, seq, &p[(seq - 900) as usize], Some(at));
        }
        peer_only.set_gain(2, 0.75);

        // The real roster cut drops the departed decoder, queue, floor and
        // control token, not just its rendered gain. An unchanged peer keeps
        // its queued frames and exact gain while the full roster shrinks.
        m.retain(&[2]);
        assert_eq!(m.speakers.len(), 1);
        assert!(!m.gains.contains_key(&1) && !m.muted.contains(&3));
        assert!(retired_controls.upgrade().is_none());
        assert_eq!(m.owns_member_controls(2, &peer_controls), Some(true));
        let mut out = [0.0; FRAME];
        let mut expected = [0.0; FRAME];
        m.pull_at(&mut out, at);
        peer_only.pull_at(&mut expected, at);
        assert_eq!(out, expected);

        // The same raw SSRC is a new allocation. It must neither consume
        // old speech nor inherit a higher sequence floor or personal gain.
        m.push_or_discard(1, 1, &p[2], Some(at));
        m.push_or_discard(1, 2, &p[3], Some(at));
        assert_eq!(m.speakers.len(), 2);
        assert_eq!(m.owns_member_controls(2, &peer_controls), Some(true));
        let fresh = &m.speakers[&1];
        assert_eq!((fresh.played_through, fresh.next, fresh.gain), (None, None, 1.0));
        assert!(fresh.decoder.is_none() && fresh.decoded.is_empty());
        assert_eq!(fresh.queue.keys().copied().collect::<Vec<_>>(), [1, 2]);
        peer_only.push_or_discard(1, 1, &p[2], Some(at));
        peer_only.push_or_discard(1, 2, &p[3], Some(at));
        let mut heard = false;
        for _ in 0..2 {
            m.pull_at(&mut out, at);
            peer_only.pull_at(&mut expected, at);
            assert_eq!(out, expected);
            heard |= rms(&out) > 0.0;
        }
        assert!(heard && m.speakers[&1].played_through.is_some());
        assert_eq!(m.owns_member_controls(2, &peer_controls), Some(true));
    }

    #[test]
    fn w36_each_silence_gate_discards_backlog_without_output_callbacks() {
        let p = pulse_packet();
        for gate in 0..4 {
            let mut m = Mixer::new(1.0);
            m.push(7, 10, &p);
            m.push(7, 11, &p);
            // Simulate decoded data and a talking hangover in the same stream.
            let s = m.speakers.get_mut(&7).unwrap();
            s.decoded.extend([0.2; FRAME]);
            s.last_audible_mix = Some(Instant::now());
            match gate {
                0 => m.set_muted(7, true),
                1 => m.set_gain(7, 0.0),
                2 => m.set_deaf(true),
                _ => m.set_master(0.0),
            }
            assert!(m.speakers[&7].queue.is_empty() && m.speakers[&7].decoded.is_empty());
            assert_eq!(m.speakers[&7].played_through, Some(11));
            assert_eq!(m.speakers[&7].next, None);
            assert!(m.talking().is_empty());
            // Backpressure: no pull at all while stopped/inaudible.
            for seq in 12..40 {
                m.push(7, seq, &p);
            }
            assert!(m.speakers[&7].queue.is_empty());
            assert_eq!(m.speakers[&7].played_through, Some(39));
            match gate {
                0 => m.set_muted(7, false),
                1 => m.set_gain(7, 1.0),
                2 => m.set_deaf(false),
                _ => m.set_master(1.0),
            }
            // Reopen without new ingress: no queued speech, PLC or replay.
            m.push(7, 38, &p);
            m.push(7, 39, &p);
            assert_eq!(pull(&mut m), [0.0; FRAME]);
            assert!(m.speakers[&7].queue.is_empty());
            m.push(7, 40, &p);
            m.push(7, 41, &p);
            assert_eq!(m.speakers[&7].queue.len(), 2);
            assert!(pull(&mut m).iter().all(|s| s.is_finite()));
            assert_eq!(m.speakers[&7].played_through, Some(40));
        }
    }

    #[test]
    fn w36_receive_discontinuity_and_departure_retire_tails() {
        let p = pulse_packet();
        let mut m = Mixer::new(1.0);
        m.set_gain(7, 2.0);
        m.push(7, 10, &p);
        m.push(7, 11, &p);
        let s = m.speakers.get_mut(&7).unwrap();
        s.decoded.extend([0.3; FRAME]);
        s.last_audible_mix = Some(Instant::now());
        m.clear_received_audio();
        m.push(7, 10, &p);
        m.push(7, 11, &p);
        assert_eq!(pull(&mut m), [0.0; FRAME]);
        assert_eq!(m.gains[&7], 2.0);
        assert!(m.talking().is_empty());
        // Bounded buffer overflow also cuts the old decoded tail.
        m.speakers.get_mut(&7).unwrap().decoded.extend([0.3; FRAME]);
        for seq in 12..(12 + MAX_QUEUE as u64 + 1) {
            m.push(7, seq, &p);
        }
        assert_eq!(m.speakers[&7].queue.len(), KEEP_AFTER_SKIP);
        assert!(m.speakers[&7].decoded.is_empty());
        assert_eq!(m.speakers[&7].played_through, Some(12 + MAX_QUEUE as u64 - KEEP_AFTER_SKIP as u64));
        m.retain(&[]);
        assert!(m.speakers.is_empty() && m.gains.is_empty());
        assert_eq!(pull(&mut m), [0.0; FRAME]);
        // ReceivePolicy may admit the same SSRC for a new exact member; this
        // is a clean decoder/control state, not the departed user's tail.
        m.push(7, 0, &p);
        let fresh = &m.speakers[&7];
        assert_eq!(fresh.gain, 1.0);
        assert_eq!(fresh.played_through, None);
        assert!(fresh.decoded.is_empty());
    }

    /// Encode 20/10/20 ms from one synthetic stream. The live Encoder
    /// intentionally accepts only 20 ms microphone frames; a received Opus
    /// packet may legitimately be 10 ms. Keep this fixture's raw codec local
    /// to the test, with finite generated samples and an owned encoder.
    fn short_opus_sequence() -> [Vec<u8>; 3] {
        fixture_opus_sequence([FRAME, FRAME / 2, FRAME])
    }
    fn fixture_opus_sequence<const N: usize>(lengths: [usize; N]) -> [Vec<u8>; N] {
        use opusic_sys as sys;
        struct FixtureEncoder(*mut sys::OpusEncoder);
        impl Drop for FixtureEncoder {
            fn drop(&mut self) {
                // SAFETY: exclusively owned successful encoder, dropped once.
                unsafe { sys::opus_encoder_destroy(self.0) };
            }
        }
        let mut error = 0;
        // SAFETY: valid 48 kHz mono VOIP settings; writable error result.
        let raw = unsafe {
            sys::opus_encoder_create(crate::codec::SAMPLE_RATE as i32, 1, sys::OPUS_APPLICATION_VOIP, &mut error)
        };
        assert!(!raw.is_null());
        let e = FixtureEncoder(raw);
        assert_eq!(error, sys::OPUS_OK);
        let mut pcm = [0.0f32; FRAME * 3];
        for (i,sample) in pcm.iter_mut().enumerate() {
            *sample = if (i / 16) % 2 == 0 { 0.15 } else { -0.15 };
        }
        lengths.map(|len| {
            assert!([FRAME / 8, FRAME / 2, FRAME, FRAME * 2, FRAME * 3].contains(&len));
            let mut packet = [0u8; 1275];
            // SAFETY: valid Opus 2.5/10/20/40/60 ms length, finite mono buffer,
            // uniquely owned encoder and correctly sized writable payload.
            let count = unsafe {
                sys::opus_encode_float(e.0, pcm.as_ptr(), len as i32, packet.as_mut_ptr(), packet.len() as i32)
            };
            assert!(count > 0 && (count as usize) <= packet.len());
            packet[..count as usize].to_vec()
        })
    }

    /// Establish the real prebuffer, predictor and accepted short decode.
    /// Only then replace the decoded sample values to make the existing
    /// exact additive and fade assertions independent of codec coefficients.
    fn prime_short_pcm(m: &mut Mixer) -> Vec<u8> {
        let [first, short, next] = short_opus_sequence();
        m.push(7, 9, &first);
        assert_eq!(pull(m), [0.0; FRAME]); // a single packet cannot start playout
        assert!(m.speakers[&7].decoder.is_none());
        m.push(7, 10, &short);
        pull(m); // real prebuffer start and a complete 20 ms playout
        let s = m.speakers.get_mut(&7).unwrap();
        assert!(s.decoder.is_some());
        assert_eq!(s.played_through, Some(9));
        assert!(s.decoded.is_empty() && s.queue.contains_key(&10));
        assert!(s.decode_next(&mut [0.0; MAX_DECODED])); // real accepted packet, not a synthetic cursor
        assert!(s.queue.is_empty());
        assert_eq!(s.played_through, Some(10));
        assert_eq!(s.next, Some(11));
        assert_eq!(s.decoded.len(), FRAME / 2);
        for sample in &mut s.decoded { *sample = 0.5; }
        next
    }

    #[test]
    fn w43_short_pcm_leaves_next_real_packet_and_other_speaker_intact() {
        let mut m = Mixer::new(1.0);
        let p = prime_short_pcm(&mut m);
        m.speakers.insert(8, Speaker::new(1.0));
        let short = FRAME / 2;
        m.speakers.get_mut(&8).unwrap().decoded.extend([-0.125; FRAME]);

        let out = pull(&mut m);
        assert_eq!(out[0], 0.375);
        assert!(out[short - FRAME / 20] > out[short - 2]);
        assert_eq!(out[short - 1], -0.125);
        assert!(out[short..].iter().all(|&x| x == -0.125));
        let s = &m.speakers[&7];
        assert_eq!(s.next, Some(11));
        assert_eq!(s.played_through, Some(10));
        assert_eq!(s.concealed, 0);
        assert!(s.decoded.is_empty());
        // The real packet arriving in the following tick is not a late replay.
        m.push(7, 11, &p);
        assert!(m.speakers[&7].queue.contains_key(&11));
        pull(&mut m);
        let s = &m.speakers[&7];
        assert_eq!(s.played_through, Some(11));
        assert_eq!(s.next, Some(12));
        assert_eq!(s.concealed, 0);
        assert!(s.decoder.is_some() && s.queue.is_empty() && s.decoded.is_empty());
    }

    #[test]
    fn w50_actual_short_opus_packet_does_not_preconsume_next_sequence() {
        let [first, short, next] = short_opus_sequence();
        let mut m = Mixer::new(1.0);
        m.push(7, 9, &first);
        assert_eq!(pull(&mut m), [0.0; FRAME]);
        m.push(7, 10, &short);
        pull(&mut m);
        assert_eq!(m.speakers[&7].played_through, Some(9));

        // The receiver naturally consumes a 10 ms packet on the next pull.
        // Its missing half must be zero, not a whole premature PLC frame.
        let tail = pull(&mut m);
        assert!(tail[FRAME / 2..].iter().all(|x| *x == 0.0));
        let s = &m.speakers[&7];
        assert_eq!(s.next, Some(11));
        assert_eq!(s.played_through, Some(10));
        assert_eq!(s.concealed, 0);
        assert!(s.decoder.is_some() && s.decoded.is_empty());
        m.push(7, 11, &next);
        assert!(m.speakers[&7].queue.contains_key(&11));
        let following = pull(&mut m);
        assert!(rms(&following) > 0.0);
        let s = &m.speakers[&7];
        assert_eq!(s.played_through, Some(11));
        assert_eq!(s.next, Some(12));
        assert_eq!(s.concealed, 0);
        assert!(s.queue.is_empty() && s.decoded.is_empty());
        m.push(7, 11, &next);
        assert!(m.speakers[&7].queue.is_empty(), "the already played packet is a late replay");
    }

    #[test]
    fn w43_short_underrun_cannot_resurrect_after_mute_or_departure() {
        let mut m = Mixer::new(1.0);
        let p = prime_short_pcm(&mut m);
        pull(&mut m);
        m.push(7, 11, &p);
        m.push(7, 12, &p);
        m.set_muted(7, true);
        m.set_muted(7, false);
        m.push(7, 11, &p);
        m.push(7, 12, &p);
        assert_eq!(pull(&mut m), [0.0; FRAME]);
        assert!(m.speakers[&7].queue.is_empty());
        assert!(m.talking().is_empty());

        m.retain(&[]);
        m.push(7, 0, &p);
        assert_eq!(pull(&mut m), [0.0; FRAME]);
        let fresh = &m.speakers[&7];
        assert_eq!(fresh.played_through, None);
        assert!(fresh.decoded.is_empty());
        assert_eq!(fresh.queue.len(), 1);
    }

    #[test]
    fn w46_discard_and_catch_up_wait_for_a_real_pull_before_decoding() {
        let p = pulse_packet();
        let mut m = Mixer::new(1.0);
        for seq in 0..10 {
            m.discard_received_packet(7, seq, &p);
        }
        let s = &m.speakers[&7];
        assert_eq!(s.played_through, Some(9));
        assert!(s.queue.is_empty() && s.decoder.is_none());
        m.push(7, 8, &p);
        m.push(7, 9, &p);
        assert_eq!(pull(&mut m), [0.0; FRAME]);

        for seq in 10..100 {
            m.push(7, seq, &p);
        }
        let s = &m.speakers[&7];
        let newest_start = *s.queue.keys().next().unwrap();
        assert!(newest_start >= 100 - MAX_QUEUE as u64);
        assert_eq!(s.played_through, Some(newest_start - 1));
        assert!(s.decoder.is_none() && s.decoded.is_empty());
        assert!((0..4).any(|_| rms(&pull(&mut m)) > 0.0));
        assert!(m.speakers[&7].decoder.is_some());
    }

    #[test]
    fn w52_m25j_zero_sample_tick_ramps_only_recovered_speaker_with_staggered_mute() {
        let packets = packets(5);
        let mut mix = Mixer::new(1.0);
        mix.push(7, 1, &packets[0]);
        mix.push(7, 2, &packets[1]);
        pull(&mut mix);
        assert!(rms(&pull(&mut mix)) > 0.0);
        assert_eq!(mix.speakers[&7].applied_gain, 1.0);
        for (id, sample) in [(8, 0.125), (9, 0.0625)] {
            let mut peer = Speaker::new(1.0);
            peer.decoded.extend([sample; FRAME]);
            mix.speakers.insert(id, peer);
        }

        // Actual invalid Opus frame advances only this confirmed sequence;
        // decoder remains live but this entire playout tick contributes zero.
        mix.push(7, 3, &[0x03]); // code 3 without required count
        assert_eq!(pull(&mut mix), [0.1875; FRAME]);
        let a = &mix.speakers[&7];
        assert!(a.decoder.is_some() && a.decoded.is_empty());
        assert_eq!(a.played_through, Some(3));
        assert_eq!(a.applied_gain, 0.0);

        // While A recovers from the gap, B is muted; C must stay continuous.
        mix.set_muted(8, true);
        mix.push(8, 40, &packets[0]);
        mix.push(7, 4, &packets[3]);
        let a = mix.speakers.get_mut(&7).unwrap();
        assert!(a.decode_next(&mut [0.0; MAX_DECODED])); // real decoder output for the exact next tick
        assert_eq!(a.played_through, Some(4));
        assert_eq!(a.decoded.len(), FRAME);
        let raw: Vec<_> = a.decoded.iter().copied().collect();
        mix.speakers.get_mut(&9).unwrap().decoded.extend([0.0625; FRAME]);
        let resumed = pull(&mut mix);
        assert!(rms(&raw) > 0.0);
        for (index, (&actual, &sample)) in resumed.iter().zip(&raw).enumerate() {
            let bounded = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
            let expected = soft_clip(0.0625 + bounded * frame_gain(0.0, 1.0, index));
            assert!((actual - expected).abs() < 1e-6, "sample {index}");
        }
        assert_eq!(mix.speakers[&9].applied_gain, 1.0);
        assert!(mix.speakers[&8].decoded.is_empty());

        // Next staggered cut: B reopens but its muted sequence never replays;
        // A departs and all previous PCM and predictor state are retired.
        mix.set_muted(8, false);
        mix.push(8, 40, &packets[0]);
        assert!(mix.speakers[&8].queue.is_empty());
        mix.retain(&[8, 9]);
        assert!(!mix.speakers.contains_key(&7));
        mix.push(7, 1, &packets[4]); // newly admitted low-sequence incarnation
        mix.speakers.get_mut(&9).unwrap().decoded.extend([0.0625; FRAME]);
        assert_eq!(pull(&mut mix), [0.0625; FRAME]); // lone short packet cannot start
        assert!(mix.speakers[&7].decoded.is_empty());
    }

    #[test]
    fn m28k_playout_ingress_reserves_and_reuses_decoder_across_personal_cuts() {
        let a = packets(8);
        let b = packets(6);
        let start = Instant::now();
        let tick = Duration::from_millis(20);
        let mut both = Mixer::new(1.0);
        let mut b_only = Mixer::new(1.0);
        for seq in 0..2 {
            both.push_or_discard(7, seq, &a[seq as usize], Some(start));
            both.push_or_discard(8, seq, &b[seq as usize], Some(start));
            b_only.push_or_discard(8, seq, &b[seq as usize], Some(start));
        }
        let id = both.speakers[&7].prepared_decoder.as_ref().unwrap().allocation_identity();
        let other = both.speakers[&8].prepared_decoder.as_ref().unwrap().allocation_identity();
        assert_ne!(id, other);
        assert!(both.speakers[&7].decoder.is_none());
        let capacity = both.speakers[&7].decoded.capacity();
        assert!(capacity >= DECODE_CAPACITY);
        let mut out = [0.0; FRAME];
        let mut expected = [0.0; FRAME];
        both.pull_at(&mut out, start);
        b_only.pull_at(&mut expected, start);
        assert!(rms(&out) > 0.0);
        assert_eq!(both.speakers[&7].decoder.as_ref().unwrap().allocation_identity(), id);

        // A's remaining queued/predictor audio cannot leak into B when A
        // is muted; B's actual Opus and gain cadence must match in isolation.
        both.set_muted(7, true);
        assert!(both.speakers[&7].decoder.is_none());
        assert!(both.speakers[&7].decoded.is_empty());
        assert_eq!(both.speakers[&7].prepared_decoder.as_ref().unwrap().allocation_identity(), id);
        for seq in 2..4 {
            let at = start + tick * (seq - 1) as u32;
            both.push_or_discard(7, seq, &a[seq as usize], Some(at));
            both.push_or_discard(8, seq, &b[seq as usize], Some(at));
            b_only.push_or_discard(8, seq, &b[seq as usize], Some(at));
            both.pull_at(&mut out, at);
            b_only.pull_at(&mut expected, at);
            assert_eq!(out, expected);
            assert_eq!(both.speakers[&8].decoder.as_ref().unwrap().allocation_identity(), other);
        }
        both.set_muted(7, false);
        both.retain(&[7]); // B departed; no stale PCM/predictor may survive
        assert!(!both.speakers.contains_key(&8));
        let at = start + tick * 3;
        both.push_or_discard(7, 3, &a[3], Some(at)); // already retired
        both.push_or_discard(7, 4, &a[4], Some(at));
        both.pull_at(&mut out, at);
        assert_eq!(out, [0.0; FRAME]); // one short packet cannot start
        both.push_or_discard(7, 5, &a[5], Some(at));
        let mut fresh_a = Mixer::new(1.0);
        for seq in 4..6 {
            fresh_a.push_or_discard(7, seq, &a[seq as usize], Some(at));
        }
        for i in 0..2 {
            both.pull_at(&mut out, at + tick * i);
            fresh_a.pull_at(&mut expected, at + tick * i);
            assert_eq!(out, expected, "reset speaker matches a fresh predictor");
        }
        let speaker = &both.speakers[&7];
        assert_eq!(speaker.decoder.as_ref().unwrap().allocation_identity(), id);
        assert_eq!(speaker.decoded.capacity(), capacity);
        assert_eq!(speaker.played_through, Some(5));

        // A sparse receive/output gap expires its old predictor without
        // allocating a second decoder or letting PLC enter the new segment.
        let resumed_at = at + tick * 2 + MAX_PLAYOUT_AGE;
        both.pull_at(&mut out, resumed_at);
        assert_eq!(out, [0.0; FRAME]);
        assert_eq!(both.speakers[&7].prepared_decoder.as_ref().unwrap().allocation_identity(), id);
        assert!(both.speakers[&7].decoder.is_none());
        let mut after_gap = Mixer::new(1.0);
        for seq in 6..8 {
            both.push_or_discard(7, seq, &a[seq as usize], Some(resumed_at));
            after_gap.push_or_discard(7, seq, &a[seq as usize], Some(resumed_at));
        }
        both.pull_at(&mut out, resumed_at);
        after_gap.pull_at(&mut expected, resumed_at);
        assert_eq!(out, expected);
        assert_eq!(both.speakers[&7].decoder.as_ref().unwrap().allocation_identity(), id);
    }

    #[test]
    fn m43h_stream_replacement_mute_ramp_and_expiry_preserve_the_peer() {
        let at = Instant::now();
        let mut out = [0.0; FRAME];
        for (replacement, sign) in [(7, 1.0), (70, -1.0)] {
            let mut m = Mixer::new(1.0);
            m.set_gain(7, 1.5);
            m.set_gain(8, 1.0);
            let old_lease = m.bind_member_controls(7);
            let peer_lease = m.bind_member_controls(8);
            // Only the decoder output is synthetic. Keep production mix,
            // roster retirement, personal controls and expiry in the loop.
            let feed = |m: &mut Mixer, id, sample| {
                let speaker = m.packet_speaker(id).unwrap();
                assert!(speaker.decoded.is_empty());
                speaker.decoded.extend([sample; FRAME]);
            };
            feed(&mut m, 7, sign * 0.45);
            feed(&mut m, 8, sign * 0.25);
            m.pull_at(&mut out, at);
            assert!(out.iter().all(|x| (0.8..=1.0).contains(&(sign * x))));

            // The roster owner has proved this is a replacement. Its old
            // unplayed tail and lease must go, unlike the retained peer.
            m.speakers.get_mut(&7).unwrap().decoded.extend([sign * 0.375; FRAME / 2]);
            m.speakers.get_mut(&7).unwrap().played_through = Some(90);
            m.retain(&[8]);
            assert!(!m.speakers.contains_key(&7));
            assert!(old_lease.upgrade().is_none());
            assert_eq!(m.owns_member_controls(8, &peer_lease), Some(true));
            assert!(m.member_controls(replacement).is_none());

            // The replacement's own controls arrive while the peer changes
            // gain. Its discarded packet is never revived by the unmute.
            m.set_gain(replacement, 0.5);
            m.set_muted(replacement, true);
            m.discard_received_packet(replacement, 1, &[1]);
            m.set_gain(8, 2.0);
            feed(&mut m, 8, sign * 0.25);
            m.pull_at(&mut out, at + Duration::from_millis(20));
            for (i, &x) in out.iter().enumerate() {
                assert_eq!(x, sign * 0.25 * frame_gain(1.0, 2.0, i), "peer ramp at {i}");
            }
            assert_eq!(m.speakers[&replacement].played_through, Some(1));
            m.set_muted(replacement, false);
            m.push_or_discard(replacement, 1, &[1], Some(at));
            assert!(m.speakers[&replacement].queue.is_empty());

            // The first accepted replacement PCM ramps from zero. Invalid
            // samples add nothing, and the output still limits the live sum.
            let accepted_at = at + Duration::from_millis(40);
            feed(&mut m, replacement, sign * 0.75);
            let new = m.speakers.get_mut(&replacement).unwrap();
            new.decoded[0] = f32::NAN;
            new.decoded[1] = f32::INFINITY;
            new.source_arrived = Some(accepted_at);
            feed(&mut m, 8, sign * 0.4);
            m.pull_at(&mut out, accepted_at);
            assert_eq!(&out[..2], &[sign * 0.8; 2]);
            assert!(out.iter().all(|x| (0.8..=1.0).contains(&(sign * x))));
            assert!(sign * out[FRAME - 1] > sign * out[FRAME / 2]);

            let deadline = accepted_at + MAX_PLAYOUT_AGE;
            feed(&mut m, replacement, sign * 0.75);
            feed(&mut m, 8, sign * 0.25);
            m.pull_at(&mut out, deadline - Duration::from_millis(1));
            assert!(out.iter().all(|x| sign * x > 0.8), "tail is live before its deadline");
            feed(&mut m, replacement, sign * 0.75);
            feed(&mut m, 8, sign * 0.25);
            m.pull_at(&mut out, deadline);
            assert_eq!(out, [sign * 0.5; FRAME], "expiry must affect only its own stream");
            assert!(m.speakers[&replacement].decoded.is_empty());
            assert_eq!(m.member_controls(replacement), Some((0.5, false)));
            assert_eq!(m.speakers[&replacement].played_through, Some(1));
        }
    }

    #[test]
    fn m44r_burst_roster_short_tail_and_gain_ramps_remain_per_stream() {
        let start = Instant::now();
        let tick = Duration::from_millis(20);
        let mut mixed = Mixer::new(1.0);
        let mut out = [0.0; FRAME];
        let feed = |m: &mut Mixer, id, len, value| {
            m.packet_speaker(id).unwrap().decoded.extend((0..len).map(|_| value));
        };

        // 8 leaves with unplayed PCM and controls. 7 remains audible through
        // the entire burst; the retained member's control lease stays live
        // until its own edit, not just because the roster changes.
        mixed.set_gain(7, 1.0);
        mixed.set_gain(8, 2.0);
        let keep = mixed.bind_member_controls(7);
        let departed = mixed.bind_member_controls(8);
        feed(&mut mixed, 7, FRAME, 0.125);
        feed(&mut mixed, 8, FRAME + FRAME / 2, 0.125);
        mixed.pull_at(&mut out, start);
        assert_eq!(out, [0.375; FRAME]);
        assert_eq!(mixed.speakers[&8].decoded.len(), FRAME / 2);
        mixed.speakers.get_mut(&8).unwrap().played_through = Some(90);
        mixed.retain(&[7, 9]);
        assert!(departed.upgrade().is_none());
        assert_eq!(mixed.owns_member_controls(7, &keep), Some(true));
        assert!(mixed.member_controls(8).is_none());

        // The new member's short negative contribution fades to zero
        // independently of 7's full positive 1 -> 2 gain ramp.
        mixed.set_gain(7, 2.0);
        mixed.set_gain(9, 0.5);
        feed(&mut mixed, 7, FRAME, 0.125);
        feed(&mut mixed, 9, FRAME / 2, -0.25);
        mixed.pull_at(&mut out, start + tick);
        for (i, &sample) in out.iter().enumerate() {
            let progress = (i + 1) as f32 / FRAME as f32;
            let fade_frames = FRAME / 20;
            let remaining = (FRAME / 2).saturating_sub(i + 1);
            let short_weight = remaining.min(fade_frames) as f32 / fade_frames as f32;
            let expected = 0.125 * (1.0 + progress) - 0.125 * short_weight;
            assert!((sample - expected).abs() < 1e-6, "short mix at {i}");
        }
        assert_eq!(mixed.talking_at(start + tick), vec![7, 9]);
        assert_eq!(mixed.speakers[&7].applied_gain, 2.0);
        assert_eq!(mixed.speakers[&9].applied_gain, 0.0);

        // There is no output tick between the mute and unmute: both an
        // unplayed tail and packets spanning the cut must remain retired.
        let packet = pulse_packet();
        let at = start + tick * 2;
        feed(&mut mixed, 9, FRAME / 2, -0.75);
        mixed.push_or_discard(9, 20, &packet, Some(at));
        mixed.set_muted(9, true);
        mixed.push_or_discard(9, 21, &packet, Some(at));
        mixed.set_muted(9, false);
        for seq in 20..=21 {
            mixed.push_or_discard(9, seq, &packet, Some(at));
        }
        assert_eq!(mixed.speakers[&9].played_through, Some(21));
        assert!(mixed.speakers[&9].queue.is_empty());
        assert!(mixed.speakers[&9].decoded.is_empty());
        mixed.set_gain(7, 0.5);
        feed(&mut mixed, 7, FRAME, 0.125);
        mixed.push_or_discard(8, 30, &packet, Some(at));
        mixed.pull_at(&mut out, at);
        for (i, &sample) in out.iter().enumerate() {
            let expected = 0.125 * (2.0 - 1.5 * ((i + 1) as f32 / FRAME as f32));
            assert!((sample - expected).abs() < 1e-6, "peer-only ramp at {i}");
        }
        assert_eq!(mixed.talking_at(at), vec![7]);
        assert_eq!(mixed.speakers[&8].queue.len(), 1);
        assert_eq!(mixed.speakers[&8].gain, 1.0);

        // Real synthetic Opus accepted after the cuts must equal the sum of
        // two fresh independent receivers and the uninterrupted peer.
        let at = at + tick;
        let mut eight = Mixer::new(1.0);
        let mut nine = Mixer::new(1.0);
        nine.set_gain(9, 0.5);
        eight.push_or_discard(8, 30, &packet, Some(at - tick));
        eight.push_or_discard(8, 31, &packet, Some(at));
        mixed.push_or_discard(8, 31, &packet, Some(at));
        for seq in 22..=23 {
            mixed.push_or_discard(9, seq, &packet, Some(at));
            nine.push_or_discard(9, seq, &packet, Some(at));
        }
        let mut a = [0.0; FRAME];
        let mut b = [0.0; FRAME];
        for i in 0..2 {
            let now = at + tick * i;
            feed(&mut mixed, 7, FRAME, 0.125);
            mixed.pull_at(&mut out, now);
            eight.pull_at(&mut a, now);
            nine.pull_at(&mut b, now);
            assert!(rms(&a) > 0.0 && rms(&b) > 0.0);
            for ((&sample, &left), &right) in out.iter().zip(&a).zip(&b) {
                let expected = 0.0625 + left + right;
                assert!(expected.abs() <= 0.8, "unclipped fixture");
                assert!((sample - expected).abs() < 1e-6, "fresh peer mix at tick {i}");
            }
        }
        assert_eq!(mixed.speakers[&8].played_through, Some(31));
        assert_eq!(mixed.speakers[&9].played_through, Some(23));
    }


    #[test]
    fn w36_gain_ramps_one_frame_but_zero_is_immediate() {
        let mut m = Mixer::new(1.0);
        m.speakers.insert(7, Speaker::new(1.0));
        let fill = |m: &mut Mixer| {
            m.speakers.get_mut(&7).unwrap().decoded.extend([0.1; FRAME]);
        };
        fill(&mut m);
        m.set_gain(7, 2.0);
        let first = pull(&mut m);
        assert!(first[0] > 0.1 && first[0] < 0.101);
        assert!((first[FRAME - 1] - 0.2).abs() < 1e-6);
        assert!(first.windows(2).all(|p| p[1] >= p[0] && p[1] - p[0] < 0.001));
        fill(&mut m);
        m.set_master(2.0);
        let second = pull(&mut m);
        assert!(second[0] > 0.2 && second[0] < 0.201);
        assert!((second[FRAME - 1] - 0.4).abs() < 1e-6);
        fill(&mut m);
        m.set_gain(7, 0.0);
        assert_eq!(pull(&mut m), [0.0; FRAME]);
        assert!(m.speakers[&7].decoded.is_empty());
        // Simultaneous maximum gain plus non-finite input stays bounded; no
        // one non-finite sample can contaminate the rest of the mix.
        m.set_gain(7, 4.0);
        m.set_master(4.0);
        for id in 8..=MAX_SPEAKERS as u32 + 6 {
            m.speakers.insert(id, Speaker::new(4.0));
        }
        for s in m.speakers.values_mut() {
            s.decoded.extend([1.0; FRAME]);
        }
        m.speakers.get_mut(&7).unwrap().decoded[0] = f32::NAN;
        let saturated = pull(&mut m);
        assert!(saturated.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(saturated.iter().all(|s| *s >= 0.8));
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

    #[test]
    fn w53_repeated_catchup_never_replays_or_disturbs_live_peer() {
        let peer = packets(121);
        let [long] = fixture_opus_sequence([3 * FRAME]);
        let start = Instant::now();
        let tick = Duration::from_millis(20);
        let mut room = Mixer::new(1.0);
        let mut live_peer = Mixer::new(1.0);
        room.set_gain(7, 0.25);
        for mix in [&mut room, &mut live_peer] {
            mix.set_gain(8, 0.25);
            mix.push_or_discard(8, 0, &peer[0], Some(start));
        }
        let mut fresh = Mixer::new(1.0);
        let mut out = [0.0; FRAME];
        let mut live = [0.0; FRAME];
        let mut caught_up = [0.0; FRAME];
        const CYCLE: u32 = 40;
        for i in 0..3 * CYCLE {
            let round = i / CYCLE;
            let phase = i % CYCLE;
            let at = start + i * tick;
            let first = 20 + 20 * u64::from(round);
            for mix in [&mut room, &mut live_peer] {
                mix.push_or_discard(8, u64::from(i + 1), &peer[(i + 1) as usize], Some(at));
            }
            if phase == 0 {
                // An older single short packet cannot start playout.
                room.push_or_discard(7, first, &peer[0], Some(at));
            } else if phase == 19 {
                assert_eq!(room.speakers[&7].played_through, Some(first));
                assert!(room.speakers[&7].queue.is_empty());
                // Reordered 60ms packets overflow the time budget without
                // reaching the packet-count limit. Recover only the suffix.
                for offset in [1, 2, 3, 4, 6, 5] {
                    room.push_or_discard(7, first + offset, &long, Some(at));
                }
                let stalled = &room.speakers[&7];
                assert_eq!(stalled.played_through, Some(first + 4));
                assert_eq!(
                    stalled.queue.keys().copied().collect::<Vec<_>>(),
                    [first + 5, first + 6]
                );
                fresh = Mixer::new(1.0);
                fresh.set_gain(7, 0.25);
                for offset in [5, 6] {
                    fresh.push_or_discard(7, first + offset, &long, Some(at));
                }
            }
            if phase >= 19 {
                // Try late payloads both within the discarded prefix and
                // after the kept suffix has already drained.
                for offset in [0, 2, 4] {
                    room.push_or_discard(7, first + offset, &peer[0], Some(at));
                }
            }
            room.pull_at(&mut out, at);
            live_peer.pull_at(&mut live, at);
            if phase >= 19 {
                fresh.pull_at(&mut caught_up, at);
            } else {
                caught_up.fill(0.0);
            }
            let continuous = &room.speakers[&8];
            let expected = &live_peer.speakers[&8];
            assert_eq!(continuous.played_through, expected.played_through);
            assert_eq!(continuous.decoded.len(), expected.decoded.len());
            assert_eq!(continuous.applied_gain, expected.applied_gain);
            assert!(rms(&live) > 0.0, "peer is live at tick {i}");
            if (19..25).contains(&phase) {
                assert!(rms(&caught_up) > 0.0, "new suffix is audible at tick {i}");
            }
            for (sample, (a, b)) in out.iter().zip(live.iter().zip(caught_up)) {
                let sum = a + b;
                assert!(sum.is_finite() && sum.abs() <= 0.8, "unclipped fixture");
                assert!((*sample - sum).abs() < 1e-7, "mix drift at tick {i}");
            }
            // A bogus backend frame shape must not consume either speaker.
            let before = room.speakers[&8].played_through;
            let mut short = [1.0; FRAME - 1];
            room.pull_at(&mut short, at);
            assert_eq!(short, [0.0; FRAME - 1]);
            assert_eq!(room.speakers[&8].played_through, before);
            if phase == CYCLE - 1 {
                assert_eq!(room.speakers[&7].played_through, Some(first + 6));
                assert!(room.speakers[&7].queue.is_empty());
                assert!(room.speakers[&7].decoded.is_empty());
            }
        }
    }

    #[test]
    fn w53_catchup_starts_at_playable_newest_segment_after_gap() {
        let p = packets(MAX_QUEUE + 6);
        let at = Instant::now();
        let mut room = Mixer::new(1.0);
        let mut peer = Mixer::new(1.0);
        let mut fresh = Mixer::new(1.0);
        // The mixer receives extended RTP sequences. Cross the wire wrap
        // inside the discarded prefix, then catch up across a normal gap.
        let first = u64::from(u16::MAX) - 11;
        let restart = first + 15;
        for mix in [&mut room, &mut fresh] {
            mix.set_gain(7, 0.5);
        }
        for mix in [&mut room, &mut peer] {
            mix.set_gain(8, 0.5);
            for seq in 0..4 {
                mix.push_or_discard(8, seq, &p[seq as usize], Some(at));
            }
        }
        for offset in (0..=12).chain([17, 15, 16]) {
            room.push_or_discard(7, first + offset, &p[offset as usize], Some(at));
        }
        assert_eq!(
            room.speakers[&7].queue.keys().copied().collect::<Vec<_>>(),
            [restart, restart + 1, restart + 2],
            "catch-up must not decode the stranded prefix before the ready suffix"
        );
        assert_eq!(room.speakers[&7].played_through, Some(restart - 1));
        room.push_or_discard(7, restart - 1, &p[14], Some(at)); // late skipped gap
        room.push_or_discard(7, first + 12, &p[12], Some(at)); // old buffered prefix
        assert_eq!(room.speakers[&7].queue.len(), 3);
        for offset in 15..=17 {
            fresh.push_or_discard(7, first + offset, &p[offset as usize], Some(at));
        }
        let mut out = [0.0; FRAME];
        let mut a = [0.0; FRAME];
        let mut b = [0.0; FRAME];
        for i in 0..3 {
            let now = at + Duration::from_millis(20 * i);
            room.pull_at(&mut out, now);
            fresh.pull_at(&mut a, now);
            peer.pull_at(&mut b, now);
            assert!(rms(&a) > 0.0 && rms(&b) > 0.0);
            assert_eq!(room.speakers[&7].played_through, Some(restart + i));
            assert_eq!(room.speakers[&8].played_through, peer.speakers[&8].played_through);
            for ((&sample, a), b) in out.iter().zip(a).zip(b) {
                let sum = a + b;
                assert!(sum.is_finite() && sum.abs() <= 0.8, "unclipped fixture");
                assert!((sample - sum).abs() < 1e-7, "playout differs at tick {i}");
            }
        }

        // Normal jitter (no catch-up) still permits a missing arrival,
        // and uses ordinary FEC/PLC for a confirmed gap before later audio.
        let mut ordinary = Mixer::new(1.0);
        for offset in [12, 15, 16, 17] {
            ordinary.push_or_discard(7, first + offset, &p[offset as usize], Some(at));
        }
        ordinary.pull_at(&mut out, at);
        assert_eq!(ordinary.speakers[&7].played_through, Some(first + 12));
        ordinary.pull_at(&mut out, at + Duration::from_millis(20));
        assert_eq!(ordinary.speakers[&7].played_through, Some(first + 13));
        assert_eq!(ordinary.speakers[&7].concealed, 1);
    }

    #[test]
    fn w53_catchup_keeps_fallback_when_newest_segment_has_only_one_packet() {
        let at = Instant::now();
        let p = packets(1);
        let [long] = fixture_opus_sequence([2 * FRAME]);
        // Keep the ordinary fallback even with a duration hint from a
        // 40ms packet: a hint alone does not prove decodable PCM.
        for (payload, first_retained) in [(&p[0], 12), (&long, 13)] {
            let mut m = Mixer::new(1.0);
            for seq in 0..15 {
                m.push_or_discard(7, seq, &p[0], Some(at));
            }
            m.push_or_discard(7, 17, payload, Some(at));
            let keys: Vec<_> = m.speakers[&7].queue.keys().copied().collect();
            let mut out = [0.0; FRAME];
            m.pull_at(&mut out, at);
            let expected: Vec<_> = (first_retained..=14).chain([17]).collect();
            assert_eq!(keys, expected);
            assert_eq!(m.speakers[&7].played_through, Some(first_retained));
            assert!(rms(&out) > 0.0);
        }
    }

    #[test]
    fn m55n_exact_ssrc_and_sequence_reuse_after_live_or_retired_long_decoder() {
        let old = fixture_opus_sequence([3 * FRAME, FRAME, FRAME]);
        let new = fixture_opus_sequence([2 * FRAME, FRAME, FRAME, FRAME, FRAME, FRAME]);
        let peer_packets = packets(12);
        assert_ne!(old[0], new[0]);
        let tick = Duration::from_millis(20);
        let start = Instant::now();

        // Leave with either an actively decoded two-frame tail, a prepared
        // decoder after personal mute, or a prepared decoder after global
        // loss. The next incarnation reuses *both* the SSRC and wire order.
        for retired in 0..3 {
            let mut room = Mixer::new(1.0);
            let mut peer = Mixer::new(1.0);
            let mut fresh = Mixer::new(1.0);
            let mut out = [0.0; FRAME];
            let mut b = [0.0; FRAME];
            let mut a = [0.0; FRAME];

            room.set_gain(7, 0.25);
            for mix in [&mut room, &mut peer] {
                mix.set_gain(8, 0.25);
                for seq in 0..=1 {
                    mix.push_or_discard(8, seq, &peer_packets[seq as usize], Some(start));
                }
            }
            room.push_or_discard(7, 4, &old[0], Some(start));
            room.push_or_discard(7, 5, &old[1], Some(start));
            room.pull_at(&mut out, start);
            peer.pull_at(&mut b, start);
            let old_decoder = room.speakers[&7].decoder.as_ref().unwrap().allocation_identity();
            let live_peer_decoder = room.speakers[&8].decoder.as_ref().unwrap().allocation_identity();
            assert_eq!(room.speakers[&7].played_through, Some(4));
            assert_eq!(room.speakers[&7].decoded.len(), 2 * FRAME);
            assert_eq!(room.speakers[&7].queue.keys().copied().collect::<Vec<_>>(), [5]);

            if retired != 0 {
                if retired == 1 {
                    room.set_muted(7, true);
                } else {
                    // Transport loss cuts audio before any boundary-batch
                    // discard; keep the reference peer at the same boundary.
                    room.clear_received_audio();
                    peer.clear_received_audio();
                }
                room.discard_received_packet(7, 6, &old[2]);
                let s = &room.speakers[&7];
                assert_eq!(s.played_through, Some(6));
                assert!(s.decoder.is_none() && s.decoded.is_empty() && s.queue.is_empty());
                assert_eq!(s.prepared_decoder.as_ref().unwrap().allocation_identity(), old_decoder);
            }
            let retired_lease = room.bind_member_controls(7);
            let peer_lease = room.bind_member_controls(8);
            // ReceivePolicy retires the exact departed identity before
            // installing its replacement, even for the same raw SSRC.
            room.retain(&[8]);
            assert!(!room.speakers.contains_key(&7) && !room.gains.contains_key(&7));
            assert!(!room.muted.contains(&7) && retired_lease.upgrade().is_none());
            assert_eq!(room.owns_member_controls(8, &peer_lease), Some(true));

            for mix in [&mut room, &mut fresh] {
                mix.set_gain(7, 0.5);
                mix.set_muted(7, true);
                assert_eq!(mix.member_controls(7), Some((0.5, true)));
                // These are current-incarnation packets, dropped while
                // muted; a pre-rejoin transport stamp must be rejected by
                // the actual caller before reaching this API at all.
                mix.push_or_discard(7, 4, &new[0], Some(start + tick));
                assert_eq!(mix.speakers[&7].played_through, Some(4));
                assert!(mix.speakers[&7].decoder.is_none() && mix.speakers[&7].prepared_decoder.is_none());
                assert!(mix.speakers[&7].decoded.is_empty() && mix.speakers[&7].queue.is_empty());
            }
            let new_lease = room.bind_member_controls(7);
            assert_ne!(new_lease.as_ptr(), retired_lease.as_ptr(), "same raw id, new control token");
            for mix in [&mut room, &mut peer] {
                mix.push_or_discard(8, 2, &peer_packets[2], Some(start + tick));
            }
            room.pull_at(&mut out, start + tick);
            peer.pull_at(&mut b, start + tick);
            assert_eq!(out, b, "new muted incarnation must contribute no old PCM");
            assert!(!room.talking_at(start + tick).contains(&7));

            let first = start + 2 * tick;
            for mix in [&mut room, &mut fresh] {
                mix.set_muted(7, false);
                mix.push_or_discard(7, 4, &old[0], Some(first)); // replay of a retired sequence
                assert!(mix.speakers[&7].queue.is_empty());
                mix.push_or_discard(7, 5, &new[0], Some(first)); // exact reused sequence
                assert_eq!(mix.speakers[&7].queue.keys().copied().collect::<Vec<_>>(), [5]);
                assert_eq!(mix.member_controls(7), Some((0.5, false)));
            }
            assert_eq!(room.owns_member_controls(8, &peer_lease), Some(true));

            for n in 0..4_u32 {
                let now = first + n * tick;
                for mix in [&mut room, &mut peer] {
                    let seq = u64::from(n + 3);
                    mix.push_or_discard(8, seq, &peer_packets[seq as usize], Some(now));
                }
                if n == 1 {
                    // A real short packet is missing on the new stream.
                    // After its first long packet drains, FEC/PLC owns seq6.
                    for mix in [&mut room, &mut fresh] {
                        mix.push_or_discard(7, 7, &new[2], Some(now));
                    }
                }
                if n == 3 {
                    // Late payload of the now concealed seq6 must not
                    // replace its predictor or displace the queued seq7.
                    room.push_or_discard(7, 6, &old[2], Some(now));
                    room.push_or_discard(7, 5, &old[1], Some(now));
                    assert_eq!(room.speakers[&7].queue.keys().copied().collect::<Vec<_>>(), [7]);
                }
                room.pull_at(&mut out, now);
                peer.pull_at(&mut b, now);
                fresh.pull_at(&mut a, now);
                if n == 0 {
                    assert!(rms(&a) > 0.0, "the first legitimate long packet plays without another arrival");
                    assert_eq!(room.speakers[&7].decoded.len(), FRAME);
                }
                let expected_seq = [5, 5, 6, 7][n as usize];
                assert_eq!(room.speakers[&7].played_through, Some(expected_seq));
                assert_eq!(room.speakers[&7].concealed, u32::from(n == 2));
                assert_eq!(room.speakers[&8].decoder.as_ref().unwrap().allocation_identity(), live_peer_decoder);
                assert_eq!(room.speakers[&8].played_through, peer.speakers[&8].played_through);
                for ((&sample, left), right) in out.iter().zip(a).zip(b) {
                    assert!((left + right).abs() <= 0.8, "unclipped synthetic fixture");
                    assert_eq!(sample, left + right, "rejoin differs from independent fresh + peer at tick {n}");
                }
            }
            // A loss on the *new* incarnation retires its known boundary
            // sequence, but its fresh controls and later sequence survive.
            let cut = first + 4 * tick;
            // The reference now starts with a genuinely new decoder, not
            // the same reset code as the receiver under test.
            fresh = Mixer::new(1.0);
            fresh.set_gain(7, 0.5);
            for mix in [&mut room, &mut fresh] {
                mix.clear_received_audio();
                mix.discard_received_packet(7, 8, &new[3]);
                mix.push_or_discard(7, 8, &new[3], Some(cut));
                mix.pull_at(&mut out, cut);
                assert_eq!(out, [0.0; FRAME]);
                assert_eq!(mix.speakers[&7].played_through, Some(8));
                assert_eq!(mix.member_controls(7), Some((0.5, false)));
                for seq in 9..=10 {
                    mix.push_or_discard(7, seq, &new[(seq - 5) as usize], Some(cut + tick));
                }
            }
            room.pull_at(&mut out, cut + tick);
            fresh.pull_at(&mut a, cut + tick);
            assert_eq!(out, a);
            assert!(rms(&out) > 0.0);
        }
    }

}
