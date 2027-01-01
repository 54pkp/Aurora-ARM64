// SPDX-License-Identifier: MIT
// Ported from SteamInRust (0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8); original MIT notice follows.
// MIT License
//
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
//
// Steam and the Steam logo are trademarks of Valve Corporation. SteamInRust is
// not affiliated with, endorsed or sponsored by Valve Corporation.
//

//! The encrypted audio connection to a voice server.

use crate::audio::PcmTime;
use crate::codec::MAX_PACKET_BYTES;
use crate::sdp::{AUDIO_MID, Description, LocalOffer, Setup, is_sha256_fingerprint};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use str0m::crypto::dtls::DtlsVersion;
use str0m::format::Codec;
use str0m::media::{MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{RtpWrite, Ssrc};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

/// How far a connection got, so a failure says where it stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reached {
    /// Sending reachability checks, no reply yet.
    Checking,
    /// The server replied; the encryption handshake is running.
    Reachable,
}

/// A connection that is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Connected {
    pub local: SocketAddr,
    pub took: Duration,
}

/// What happened on the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// Reachable and encrypted.
    Connected,
    /// Someone's audio.
    Audio { ssrc: u32, seq: u64, payload: Vec<u8> },
    /// The server stopped answering (it may come back).
    Lost,
    /// It's answering again.
    Back,
}

/// Keep first readiness and recovery separate. RTC may finish an earlier
/// setup just after the path goes offline; that is not a live connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkPhase {
    Connecting { offline: bool, ready: bool },
    Online,
    Lost,
    Closed,
}

impl LinkPhase {
    fn connecting() -> Self {
        Self::Connecting { offline: false, ready: false }
    }

    fn ready(&mut self) -> Option<LinkEvent> {
        match *self {
            Self::Connecting { offline: true, .. } => {
                *self = Self::Connecting { offline: true, ready: true };
                None
            }
            Self::Connecting { offline: false, .. } => {
                *self = Self::Online;
                Some(LinkEvent::Connected)
            }
            _ => None,
        }
    }

    fn path_changed(&mut self, online: bool) -> Option<LinkEvent> {
        match (*self, online) {
            (Self::Connecting { ready: true, .. }, true) => {
                *self = Self::Online;
                Some(LinkEvent::Connected)
            }
            (Self::Connecting { ready, .. }, _) => {
                *self = Self::Connecting { offline: !online, ready };
                None
            }
            (Self::Online, false) => {
                *self = Self::Lost;
                Some(LinkEvent::Lost)
            }
            (Self::Lost, true) => {
                *self = Self::Online;
                Some(LinkEvent::Back)
            }
            _ => None,
        }
    }
}

/// Session-local reception estimate for expected SSRCs, after SRTP authentication.
/// Gaps count as missing until a late packet arrives within the last 64 sequences.
/// This is not a server/RTCP loss report and does not count silence without a sequence gap.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LossStats {
    pub received: u64,
    pub missing: u64,
}

// Quality readback is a short observation, not proof of connectivity.
// Silence can be intentional; never manufacture sequence gaps from elapsed
// time. Start a new observation segment after an outage or an aged sample.
const RECEIVE_QUALITY_IDLE: Duration = Duration::from_secs(5);
const RECEIVE_QUALITY_SPAN: Duration = Duration::from_secs(10);

struct RecentLoss {
    retired: AtomicBool,
    started: PcmTime,
    last_forward: PcmTime,
    first_seq: u64,
    stats: LossStats,
}

impl RecentLoss {
    fn fresh(&self, now: PcmTime) -> bool {
        if now.monotonic < self.last_forward.monotonic {
            return false;
        }
        // Once either clock proves this segment expired, a subsequent wall
        // clock correction cannot make it current again. Readback observes
        // expiry through &self without changing packet admission.
        if now.exceeds(self.last_forward, RECEIVE_QUALITY_IDLE)
            || now.exceeds(self.started, RECEIVE_QUALITY_SPAN)
        {
            self.retired.store(true, Ordering::Relaxed);
        }
        !self.retired.load(Ordering::Relaxed)
    }

    fn start(seq: u64, now: PcmTime) -> Self {
        Self {
            started: now,
            last_forward: now,
            first_seq: seq,
            retired: AtomicBool::new(false),
            stats: LossStats { received: 1, missing: 0 },
        }
    }
}

#[derive(Default)]
struct ReceiveWindow {
    highest: Option<u64>,
    gaps: u64,
    seen: u64,
    recent: Option<RecentLoss>,
}

impl ReceiveWindow {
    // Keep the lifetime admission/duplicate filter separate from the
    // observation interval. A known late gap may correct the current
    // interval, but never starts or extends its freshness clock.
    fn observe_at(&mut self, seq: u64, stats: &mut LossStats, now: PcmTime) -> bool {
        let previous = self.highest;
        let was_gap = previous.is_some_and(|highest| {
            highest.checked_sub(seq).is_some_and(|distance| {
                distance < 64 && self.gaps & (1_u64 << distance) != 0
            })
        });
        if !self.observe(seq, stats) {
            return false;
        }
        if previous.is_none_or(|highest| seq > highest) {
            if let (Some(previous), Some(recent)) = (previous, self.recent.as_mut().filter(|recent| recent.fresh(now))) {
                let advance = seq - previous;
                recent.stats.missing = recent.stats.missing.saturating_add(advance - 1);
                recent.stats.received = recent.stats.received.saturating_add(1);
                recent.last_forward = now;
            } else {
                self.recent = Some(RecentLoss::start(seq, now));
            }
        } else if was_gap {
            if let Some(recent) = self.recent.as_mut().filter(|recent| {
                recent.fresh(now) && seq > recent.first_seq
            }) {
                recent.stats.missing = recent.stats.missing.saturating_sub(1);
                recent.stats.received = recent.stats.received.saturating_add(1);
            }
        }
        true
    }

    // The RTC supplies extended sequence numbers, including across the
    // 16-bit wire wrap. Bit 0 is the newest packet in this roster window.
    fn observe(&mut self, seq: u64, stats: &mut LossStats) -> bool {
        let Some(highest) = self.highest else {
            self.highest = Some(seq);
            self.seen = 1;
            stats.received = stats.received.saturating_add(1);
            return true;
        };
        if seq > highest {
            let advance = seq - highest;
            self.highest = Some(seq);
            if advance >= 64 {
                self.seen = 1;
                self.gaps = u64::MAX & !1;
            } else {
                self.seen = (self.seen << advance) | 1;
                self.gaps = (self.gaps << advance) | (((1_u64 << advance) - 1) & !1);
            }
            stats.missing = stats.missing.saturating_add(advance - 1);
            stats.received = stats.received.saturating_add(1);
            return true;
        }
        let distance = highest - seq;
        if distance >= 64 {
            return false;
        }
        let bit = 1_u64 << distance;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        // At startup, a packet preceding the first observation may still
        // be reordered for playout; it did not create a counted gap.
        if self.gaps & bit != 0 {
            self.gaps &= !bit;
            stats.missing = stats.missing.saturating_sub(1);
            stats.received = stats.received.saturating_add(1);
        }
        true
    }
}


// One normalized transport roster drives registration, receive-window
// retention, and the actual Audio event. It is only a numeric SSRC boundary,
// not proof of the remote account or the current engine's membership epoch.
#[derive(Debug,Default,PartialEq,Eq)]
struct ReceiveRosterDelta {
    added:Vec<u32>,
    removed:Vec<u32>,
}
fn replace_receive_roster(
    own:u32, speakers:&mut Vec<u32>, windows:&mut HashMap<u32,ReceiveWindow>, incoming:&[u32],
)->ReceiveRosterDelta {
    let mut next:Vec<_>=incoming.iter().copied().filter(|ssrc|*ssrc!=0 && *ssrc!=own).collect();
    next.sort_unstable();
    next.dedup();
    // A retained stream's registration and sequence/loss window survive
    // duplicate, reordered, or unchanged roster updates.
    let added=next.iter().copied().filter(|ssrc|!speakers.contains(ssrc)).collect();
    let removed=speakers.iter().copied().filter(|ssrc|next.binary_search(ssrc).is_err()).collect();
    windows.retain(|ssrc,_|next.binary_search(ssrc).is_ok());
    *speakers=next;
    ReceiveRosterDelta{added,removed}
}

fn receive_audio_event(
    own:u32,speakers:&[u32],windows:&mut HashMap<u32,ReceiveWindow>,stats:&mut LossStats,
    ssrc:u32,seq:u64,payload:&[u8],
)->Option<LinkEvent>{
    receive_audio_event_at(own, speakers, windows, stats, ssrc, seq, payload, PcmTime::now())
}

fn receive_audio_event_at(
    own:u32,speakers:&[u32],windows:&mut HashMap<u32,ReceiveWindow>,stats:&mut LossStats,
    ssrc:u32,seq:u64,payload:&[u8],now:PcmTime,
)->Option<LinkEvent>{
    // Reject own/zero/unlisted packets before either accounting or copying
    // data into the worker event batch. A packet already delivered in a
    // previous batch still requires the engine's current version/identity
    // check; SSRC alone cannot label a delayed packet for a reused number.
    if ssrc == 0
        || ssrc == own
        || speakers.binary_search(&ssrc).is_err()
        || payload.is_empty()
        || payload.len() > MAX_PACKET_BYTES
        || seq == u64::MAX
    {
        return None;
    }
    windows
        .entry(ssrc)
        .or_default()
        .observe_at(seq, stats, now)
        .then(|| LinkEvent::Audio {
            ssrc,
            seq,
            payload: payload.to_vec(),
        })
}

// Revocable one-shot authorization at the actual UDP egress. str0m owns an
// opaque RTP/pacing/retransmission queue; no imaginary lib API clears it.
// A discarded token can NEVER send, including after PTT re-press or regrant.
// STUN, DTLS and SRTCP reports continue so receive audio remains available.
const OUTBOUND_WINDOW: usize = 16;
const OUTBOUND_MAX_AGE: Duration = Duration::from_millis(150);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MediaId { seq: u16, timestamp: u32 }

#[derive(Default)]
struct SendGate {
    pending: std::collections::VecDeque<(MediaId, PcmTime)>,
    last_seq: Option<u64>,
    last_timestamp: Option<u32>,
    timestamp_span: u64,
    invalid: bool,
}
impl SendGate {
    fn discard(&mut self) { self.pending.clear(); }
    // Linux Instant can pause inside Link::step during system suspend. Check
    // the wall witness at final admission, even when the poll only sends control.
    fn retain_fresh(&mut self, now: PcmTime) {
        self.pending.retain(|(_, queued)| {
            now.monotonic >= queued.monotonic && !now.exceeds(*queued, OUTBOUND_MAX_AGE)
        });
    }
    fn queue(&mut self, seq: u64, timestamp: u32, now: PcmTime) -> bool {
        if self.invalid { return false; }
        // Prevent old wire identity reuse, even around 16-bit seq wrap.
        // Timestamp wrap itself is normal. Refuse a full 32-bit timestamp span
        // in one transport (roughly 24.85h) rather than alias an old token.
        if self.last_seq.is_some_and(|old| seq <= old) {
            self.invalid = true; self.discard(); return false;
        }
        if let Some(old) = self.last_timestamp {
            let delta = timestamp.wrapping_sub(old);
            if delta == 0 || delta >= 0x8000_0000 {
                self.invalid = true; self.discard(); return false;
            }
            self.timestamp_span = self.timestamp_span.saturating_add(u64::from(delta));
            if self.timestamp_span >= (1u64 << 32) {
                self.invalid = true; self.discard(); return false;
            }
        }
        self.last_seq = Some(seq);
        self.last_timestamp = Some(timestamp);
        self.retain_fresh(now);
        if self.pending.len() >= OUTBOUND_WINDOW { self.pending.pop_front(); }
        self.pending.push_back((MediaId{seq:seq as u16,timestamp},now));
        true
    }
    fn allow(&mut self, data: &[u8], ssrc: u32, pt: u8, media_allowed: bool, now: PcmTime) -> bool {
        self.retain_fresh(now);
        // Never let an RTP packet with the negotiated PT take a control shortcut.
        let matches_rtp = data.len() >= 2 && data[0] >> 6 == 2 && (data[1] & 0x7f) == pt;
        if !matches_rtp && is_control_datagram(data) { return true; }
        if !media_allowed || self.invalid || data.len() < 12 || data[0] >> 6 != 2
            || (data[1] & 0x7f) != pt || u32::from_be_bytes(data[8..12].try_into().unwrap()) != ssrc {
            return false;
        }
        let id = MediaId{seq:u16::from_be_bytes(data[2..4].try_into().unwrap()),
            timestamp:u32::from_be_bytes(data[4..8].try_into().unwrap())};
        let Some(index) = self.pending.iter().position(|(allowed,_)| *allowed == id) else { return false; };
        // One admission per packet; an RTP/NACK retransmission is never allowed
        // to resurrect speech from an old authorization (even within this call).
        self.pending.remove(index);
        true
    }
}
// Direct IPv4 UDP + DTLS-SRTP RTP mode uses RFC 7983 demux. Only recognized
// control can bypass a media token. No TURN channel, data channel, or RTP
// payload is treated as control; the negotiated Opus PT must not overlap RTCP.
fn is_control_datagram(b: &[u8]) -> bool {
    if b.len() >= 20 && b[0] <= 3 && b[4..8] == [0x21,0x12,0xa4,0x42] {
        let body = usize::from(u16::from_be_bytes([b[2],b[3]]));
        return body % 4 == 0 && body + 20 == b.len();
    }
    if b.len() >= 13 && (20..=23).contains(&b[0]) && b[1] == 0xfe
        && matches!(b[2], 0xfd | 0xff) {
        let record = usize::from(u16::from_be_bytes([b[11],b[12]]));
        return 13 + record <= b.len(); // first DTLS record, may be concatenated
    }
    // In SRTCP the version/packet type and first length remain visible. Permit
    // SR/RR/SDES/BYE, feedback and XR only; no application-specific APP payload.
    b.len() >= 8 && b[0] >> 6 == 2 && matches!(b[1],200..=203 | 205..=207)
        && (usize::from(u16::from_be_bytes([b[2],b[3]])) + 1) * 4 <= b.len()
}

#[cfg(test)]
mod voice_egress_tests {
    use super::*;
    fn rtp(seq:u16,timestamp:u32,ssrc:u32,pt:u8)->Vec<u8>{
        let mut b=vec![0x80,pt,0,0,0,0,0,0,0,0,0,0,0xaa];
        b[2..4].copy_from_slice(&seq.to_be_bytes());b[4..8].copy_from_slice(&timestamp.to_be_bytes());
        b[8..12].copy_from_slice(&ssrc.to_be_bytes());b
    }
    #[test]
    fn voice_egress_revoke_before_wire_and_after_regrant() {
        let now=PcmTime::now();
        let mut g=SendGate::default();
        assert!(g.queue(65535,u32::MAX-100,now));
        let old=rtp(65535,u32::MAX-100,7,111);
        g.discard(); // actual mute/PTT/ICE loss
        assert!(!g.allow(&old,7,111,true,now));
        assert!(g.queue(65536,859,now)); // both seq and timestamp wrap
        let fresh=rtp(0,859,7,111);
        assert!(!g.allow(&old,7,111,true,now));
        assert!(!g.allow(&fresh,7,111,false,now));
        assert!(!g.allow(&rtp(0,859,9,111),7,111,true,now));
        assert!(!g.allow(&rtp(0,859,7,112),7,111,true,now));
        assert!(g.allow(&fresh,7,111,true,now));
        assert!(!g.allow(&fresh,7,111,true,now)); // RTX/NACK/duplicate
        g.discard();
        assert!(!g.queue(65536,859,now)); // identity cannot re-enter
        assert!(g.invalid);
    }
    #[test]
    fn m42v_egress_expiry_catches_suspend_with_frozen_monotonic_clock() {
        use std::time::SystemTime;
        let now = PcmTime { monotonic: Instant::now(), wall: SystemTime::UNIX_EPOCH + Duration::from_secs(100) };
        for wall in [now.wall + OUTBOUND_MAX_AGE, now.wall - OUTBOUND_MAX_AGE] {
            let mut gate = SendGate::default();
            let old = rtp(20, 960, 7, 111);
            let fresh = rtp(21, 1920, 7, 111);
            let resumed = PcmTime { monotonic: now.monotonic, wall };
            assert!(gate.queue(20, 960, now));
            assert!(!gate.allow(&old, 7, 111, true, resumed),
                "pre-suspend speech survived at the actual wire gate");
            assert!(gate.queue(21, 1920, resumed));
            let later = tick(resumed, Duration::from_millis(1));
            assert!(!gate.allow(&old, 7, 111, true, later));
            assert!(gate.allow(&fresh, 7, 111, true, later));
            assert!(!gate.allow(&fresh, 7, 111, true, later));
        }
    }

    #[test]
    fn m42v_egress_queue_and_control_observation_retire_old_tokens() {
        use std::time::SystemTime;
        let now = PcmTime { monotonic: Instant::now(), wall: SystemTime::UNIX_EPOCH };
        let resumed = PcmTime { wall: now.wall + OUTBOUND_MAX_AGE, ..now };
        let control = [0x80, 201, 0, 1, 0, 0, 0, 0];
        let mut gate = SendGate::default();
        assert!(gate.queue(20, 960, now));
        assert!(gate.allow(&control, 7, 111, false, resumed));
        assert!(gate.pending.is_empty(), "a control-only poll still observes the discontinuity");

        let mut gate = SendGate::default();
        assert!(gate.queue(20, 960, now));
        assert!(gate.queue(21, 1920, resumed));
        assert_eq!(gate.pending.len(), 1, "retired token must not share the fresh queue");
        assert!(!gate.allow(&rtp(20, 960, 7, 111), 7, 111, true, resumed));
        assert!(gate.allow(&rtp(21, 1920, 7, 111), 7, 111, true, resumed));
    }

    fn tick(time: PcmTime, elapsed: Duration) -> PcmTime {
        PcmTime { monotonic: time.monotonic + elapsed, wall: time.wall + elapsed }
    }

    #[test]
    fn voice_egress_controls_survive_and_unknown_packets_deny() {
        let now=PcmTime::now();let mut g=SendGate::default();
        let mut stun=[0u8;20];stun[4..8].copy_from_slice(&[0x21,0x12,0xa4,0x42]);
        let mut dtls=[0u8;13];dtls[0]=22;dtls[1]=0xfe;dtls[2]=0xfd;
        let rtcp=[0x80,201,0,1,0,0,0,0];
        for b in [&stun[..],&dtls[..],&rtcp[..]] {assert!(g.allow(b,7,111,false,now));}
        for b in [&[][..],&[0x40,0,0,0],&[0x80,204,0,1,0,0,0,0],&[0x80,111,0,1]] {assert!(!g.allow(b,7,111,true,now));}
        for seq in 1..30 {assert!(g.queue(seq,seq as u32*960,now));}
        assert!(g.pending.len()<=OUTBOUND_WINDOW);
        assert!(!g.allow(&rtp(1,960,7,111),7,111,true,now));
        assert!(!g.allow(&rtp(29,29*960,7,111),7,111,true,tick(now,OUTBOUND_MAX_AGE)));
    }
}

// Exclude old or retired speaker observations; None means unknown, not
// zero loss. The lifetime counter is still available separately.
fn receive_quality_snapshot(
    phase: LinkPhase, windows: &HashMap<u32, ReceiveWindow>, now: PcmTime,
) -> Option<LossStats> {
    if phase != LinkPhase::Online {
        return None;
    }
    windows.values().filter_map(|window| {
        window.recent.as_ref().filter(|recent| recent.fresh(now)).map(|recent| recent.stats)
    }).reduce(|a, b| LossStats {
        received: a.received.saturating_add(b.received),
        missing: a.missing.saturating_add(b.missing),
    })
}

fn receive_path_changed(
    phase: &mut LinkPhase, windows: &mut HashMap<u32, ReceiveWindow>, online: bool,
) -> Option<LinkEvent> {
    let event = phase.path_changed(online);
    if event == Some(LinkEvent::Lost) {
        for window in windows.values_mut() {
            // Do not clear the sequence window: previously emitted packets
            // remain duplicates even after this path comes back.
            window.recent = None;
        }
    }
    event
}


// The worker discards every Audio in a step that reports recovery, even if
// the RTC delivered it after Back. Keep sequence admission and lifetime loss,
// but do not publish that mixed batch as a fresh post-recovery observation.
fn finish_receive_step(events: &[LinkEvent], windows: &mut HashMap<u32, ReceiveWindow>) {
    if events.iter().any(|event| matches!(event, LinkEvent::Back)) {
        for window in windows.values_mut() {
            window.recent = None;
        }
    }
}

#[cfg(test)]
mod receive_quality_tests {
    use super::*;
    use std::time::SystemTime;

    fn tick(start: PcmTime, elapsed: Duration) -> PcmTime {
        PcmTime { monotonic: start.monotonic + elapsed, wall: start.wall + elapsed }
    }

    fn observe(
        windows: &mut HashMap<u32, ReceiveWindow>, total: &mut LossStats,
        ssrc: u32, seq: u64, at: PcmTime,
    ) -> bool {
        receive_audio_event_at(90, &[7, 11], windows, total, ssrc, seq, &[1], at).is_some()
    }

    #[test]
    fn m46y_recovery_batch_retires_quality_not_sequence_admission() {
        let start = PcmTime::now();
        let mut windows = HashMap::new();
        let mut total = LossStats::default();
        let mut phase = LinkPhase::Online;
        assert!(observe(&mut windows, &mut total, 7, 10, start));
        assert!(observe(&mut windows, &mut total, 11, 50, start));
        let mut events = vec![receive_path_changed(&mut phase, &mut windows, false).unwrap()];
        events.push(receive_path_changed(&mut phase, &mut windows, true).unwrap());
        for (ssrc, seq) in [(7, 12), (11, 52)] {
            events.push(receive_audio_event_at(
                90, &[7, 11], &mut windows, &mut total, ssrc, seq, &[1], start,
            ).unwrap());
        }
        finish_receive_step(&events, &mut windows);
        assert_eq!(receive_quality_snapshot(phase, &windows, start), None);
        assert_eq!(total, LossStats { received: 4, missing: 2 });
        assert!(!observe(&mut windows, &mut total, 7, 12, start));
        assert!(observe(&mut windows, &mut total, 7, 11, start));
        assert_eq!(receive_quality_snapshot(phase, &windows, start), None);

        // The caller can retain the old Back in its vector. Only results from
        // the current step are relevant to independently received forward audio.
        let begin = events.len();
        events.push(receive_audio_event_at(
            90, &[7, 11], &mut windows, &mut total, 11, 55, &[1], start,
        ).unwrap());
        finish_receive_step(&events[begin..], &mut windows);
        assert_eq!(receive_quality_snapshot(phase, &windows, start),
            Some(LossStats { received: 1, missing: 0 }));
    }

    #[test]
    fn m43t_quality_silence_and_late_gap_do_not_revive_stale_observation() {
        let start = PcmTime::now();
        let mut windows = HashMap::new();
        let mut total = LossStats::default();
        let snapshot = |windows: &HashMap<u32, ReceiveWindow>, at| {
            receive_quality_snapshot(LinkPhase::Online, windows, at)
        };
        assert_eq!(snapshot(&windows, start), None);
        assert!(observe(&mut windows, &mut total, 7, 10, start));
        assert!(observe(&mut windows, &mut total, 7, 13, start));
        assert!(observe(&mut windows, &mut total, 7, 11, start));
        assert_eq!(snapshot(&windows, start), Some(LossStats { received: 3, missing: 1 }));
        let late = tick(start, RECEIVE_QUALITY_IDLE);
        assert_eq!(snapshot(&windows, late), None, "silent observation is not 0% loss");
        assert!(!observe(&mut windows, &mut total, 7, 13, late));
        assert!(receive_audio_event_at(90, &[7, 11], &mut windows, &mut total, 7, 14, &[], late).is_none());
        assert!(receive_audio_event_at(90, &[7, 11], &mut windows, &mut total, 63, 14, &[1], late).is_none());
        assert!(observe(&mut windows, &mut total, 7, 12, late));
        assert_eq!(snapshot(&windows, late), None, "late old gap cannot reanimate quality");
        assert_eq!(total, LossStats { received: 4, missing: 0 });
        assert!(observe(&mut windows, &mut total, 7, 20, late));
        assert_eq!(snapshot(&windows, late), Some(LossStats { received: 1, missing: 0 }));
        assert_eq!(total, LossStats { received: 5, missing: 6 }, "lifetime gaps preserved");
        assert!(observe(&mut windows, &mut total, 7, 17, late));
        assert_eq!(snapshot(&windows, late), Some(LossStats { received: 1, missing: 0 }));
        assert!(observe(&mut windows, &mut total, 7, 22, late));
        assert_eq!(snapshot(&windows, late), Some(LossStats { received: 2, missing: 1 }));
        assert!(observe(&mut windows, &mut total, 7, 21, late));
        assert_eq!(snapshot(&windows, late), Some(LossStats { received: 3, missing: 0 }));
    }

    #[test]
    fn m43t_quality_path_loss_retirement_preserves_sequence_admission() {
        let start = PcmTime::now();
        let mut windows = HashMap::new();
        let mut total = LossStats::default();
        let mut phase = LinkPhase::Online;
        assert!(observe(&mut windows, &mut total, 7, 10, start));
        assert!(observe(&mut windows, &mut total, 7, 12, start));
        assert!(observe(&mut windows, &mut total, 11, 100, start));
        assert_eq!(receive_quality_snapshot(phase, &windows, start),
            Some(LossStats { received: 3, missing: 1 }));
        assert_eq!(receive_path_changed(&mut phase, &mut windows, false), Some(LinkEvent::Lost));
        assert_eq!(receive_quality_snapshot(phase, &windows, start), None);
        assert_eq!(receive_path_changed(&mut phase, &mut windows, false), None);
        assert_eq!(receive_path_changed(&mut phase, &mut windows, true), Some(LinkEvent::Back));
        assert_eq!(receive_quality_snapshot(phase, &windows, start), None);
        assert!(!observe(&mut windows, &mut total, 7, 12, start), "duplicate not re-admitted");
        assert!(observe(&mut windows, &mut total, 7, 11, start), "late gap keeps playout contract");
        assert_eq!(receive_quality_snapshot(phase, &windows, start), None);
        assert!(observe(&mut windows, &mut total, 11, 150, start));
        assert_eq!(receive_quality_snapshot(phase, &windows, start),
            Some(LossStats { received: 1, missing: 0 }));
        assert_eq!(receive_path_changed(&mut phase, &mut windows, true), None);
        assert_eq!(receive_quality_snapshot(phase, &windows, start),
            Some(LossStats { received: 1, missing: 0 }));
        let mut speakers = vec![7, 11];
        replace_receive_roster(90, &mut speakers, &mut windows, &[7]);
        assert_eq!(receive_quality_snapshot(phase, &windows, start), None);
        assert_eq!(receive_quality_snapshot(phase, &HashMap::new(), start), None,
            "new transport starts with no observation");
    }

    #[test]
    fn m43t_quality_is_bounded_per_speaker_and_detects_clock_discontinuity() {
        let start = PcmTime {
            monotonic: Instant::now(),
            wall: SystemTime::UNIX_EPOCH + Duration::from_secs(100),
        };
        let mut windows = HashMap::new();
        let mut total = LossStats::default();
        let snapshot = |windows: &HashMap<u32, ReceiveWindow>, at| {
            receive_quality_snapshot(LinkPhase::Online, windows, at)
        };
        assert!(observe(&mut windows, &mut total, 7, 1, start));
        assert!(observe(&mut windows, &mut total, 7, 4, start));
        assert!(observe(&mut windows, &mut total, 11, 100, start));
        for step in 1..5 {
            let at = tick(start, Duration::from_secs(2 * step));
            assert!(observe(&mut windows, &mut total, 11, 100 + step, at));
        }
        let eight = tick(start, Duration::from_secs(8));
        assert_eq!(snapshot(&windows, eight), Some(LossStats { received: 5, missing: 0 }),
            "one active speaker cannot keep an old peer's loss fresh");
        let ten = tick(start, RECEIVE_QUALITY_SPAN);
        assert_eq!(snapshot(&windows, ten), None, "bounded sample span expires even during traffic");
        assert!(observe(&mut windows, &mut total, 11, 105, ten));
        assert_eq!(snapshot(&windows, ten), Some(LossStats { received: 1, missing: 0 }));
        for wall in [ten.wall + RECEIVE_QUALITY_IDLE, ten.wall - RECEIVE_QUALITY_IDLE] {
            let resumed = PcmTime { monotonic: ten.monotonic, wall };
            assert_eq!(snapshot(&windows, resumed), None, "suspend or wall discontinuity");
        }
    }

    #[test]
    fn m44r_wall_clock_correction_cannot_revive_retired_receive_quality() {
        let start = PcmTime {
            monotonic: Instant::now() + Duration::from_secs(1),
            wall: SystemTime::UNIX_EPOCH + Duration::from_secs(100),
        };
        let restored = tick(start, Duration::from_millis(100));
        for wall in [start.wall - RECEIVE_QUALITY_IDLE, start.wall + RECEIVE_QUALITY_IDLE] {
            for observe_expiry_by_packet in [false, true] {
                let mut windows = HashMap::new();
                let mut total = LossStats::default();
                let snapshot = |windows: &HashMap<u32, ReceiveWindow>, now| {
                    receive_quality_snapshot(LinkPhase::Online, windows, now)
                };
                assert!(observe(&mut windows, &mut total, 7, 10, start));
                assert!(observe(&mut windows, &mut total, 7, 14, start));
                let earlier = PcmTime { monotonic: start.monotonic - Duration::from_millis(1), ..start };
                assert_eq!(snapshot(&windows, earlier), None);
                assert_eq!(snapshot(&windows, start), Some(LossStats { received: 2, missing: 3 }));

                // Instant can remain nearly frozen while the wall witness
                // invalidates the sample, then wall time can be corrected back.
                let discontinuity = PcmTime { monotonic: start.monotonic + Duration::from_millis(1), wall };
                if observe_expiry_by_packet {
                    assert!(observe(&mut windows, &mut total, 7, 11, discontinuity));
                } else {
                    assert_eq!(snapshot(&windows, discontinuity), None);
                }
                assert_eq!(snapshot(&windows, restored), None,
                    "a retired observation must stay unknown after wall correction");

                assert!(observe(&mut windows, &mut total, 7, 12, restored));
                assert!(!observe(&mut windows, &mut total, 7, 14, restored));
                assert_eq!(snapshot(&windows, restored), None,
                    "late admission still works but cannot refresh retired quality");
                assert!(observe(&mut windows, &mut total, 11, 100, restored));
                assert_eq!(snapshot(&windows, restored), Some(LossStats { received: 1, missing: 0 }),
                    "active peer does not revive the retired stream");
                assert!(observe(&mut windows, &mut total, 7, 16, restored));
                assert_eq!(snapshot(&windows, restored), Some(LossStats { received: 2, missing: 0 }),
                    "fresh forward admission starts a new segment without an old gap");
            }
        }
    }

    #[test]
    fn m49g_roster_remove_rejoin_drops_quality_and_keeps_retained_peer() {
        let start = PcmTime {
            monotonic: Instant::now(),
            wall: SystemTime::UNIX_EPOCH + Duration::from_secs(100),
        };
        let next = tick(start, Duration::from_millis(100));
        let mut speakers = Vec::new();
        let mut windows = HashMap::new();
        let mut total = LossStats::default();
        let packet = |speakers: &[u32], windows: &mut HashMap<u32, ReceiveWindow>,
                      total: &mut LossStats, ssrc, seq, time| {
            receive_audio_event_at(90, speakers, windows, total, ssrc, seq, &[1], time)
        };
        replace_receive_roster(90, &mut speakers, &mut windows, &[11, 7, 11, 0, 90]);
        for (ssrc, seq) in [(7, 10), (7, 14), (11, 40), (11, 42)] {
            assert!(packet(&speakers, &mut windows, &mut total, ssrc, seq, start).is_some());
        }
        assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, start),
            Some(LossStats { received: 4, missing: 4 }));

        let delta = replace_receive_roster(90, &mut speakers, &mut windows, &[11, 13, 11]);
        assert_eq!(delta, ReceiveRosterDelta { added: vec![13], removed: vec![7] });
        assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, next),
            Some(LossStats { received: 2, missing: 1 }), "left member is no longer visible");
        assert!(packet(&speakers, &mut windows, &mut total, 7, 13, next).is_none());
        assert_eq!(total, LossStats { received: 4, missing: 4 });

        let delta = replace_receive_roster(90, &mut speakers, &mut windows, &[7, 11, 7, 0, 90]);
        assert_eq!(delta, ReceiveRosterDelta { added: vec![7], removed: vec![13] });
        assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, next),
            Some(LossStats { received: 2, missing: 1 }), "rejoin does not restore retired quality");
        assert!(packet(&speakers, &mut windows, &mut total, 7, 14, next).is_some());
        assert!(packet(&speakers, &mut windows, &mut total, 7, 14, next).is_none());
        assert!(packet(&speakers, &mut windows, &mut total, 11, 42, next).is_none());
        assert!(packet(&speakers, &mut windows, &mut total, 11, 41, next).is_some());
        assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, next),
            Some(LossStats { received: 4, missing: 0 }));
        assert_eq!(total, LossStats { received: 6, missing: 3 });
    }

    #[test]
    fn m49g_roster_recovery_batch_with_same_slot_rejoin_keeps_quality_pending() {
        let start = PcmTime {
            monotonic: Instant::now(),
            wall: SystemTime::UNIX_EPOCH + Duration::from_secs(100),
        };
        let next = tick(start, Duration::from_millis(200));
        let mut phase = LinkPhase::Online;
        let mut speakers = Vec::new();
        let mut windows = HashMap::new();
        let mut total = LossStats::default();
        let packet = |speakers: &[u32], windows: &mut HashMap<u32, ReceiveWindow>,
                      total: &mut LossStats, ssrc, seq, time| {
            receive_audio_event_at(90, speakers, windows, total, ssrc, seq, &[1], time)
        };
        replace_receive_roster(90, &mut speakers, &mut windows, &[7, 11]);
        for (ssrc, seq) in [(7, 5), (7, 7), (11, 50), (11, 52)] {
            assert!(packet(&speakers, &mut windows, &mut total, ssrc, seq, start).is_some());
        }

        let mut batch = vec![receive_path_changed(&mut phase, &mut windows, false).unwrap()];
        replace_receive_roster(90, &mut speakers, &mut windows, &[11, 13]);
        assert!(!windows.contains_key(&7));
        replace_receive_roster(90, &mut speakers, &mut windows, &[11, 7, 11]);
        assert_eq!(receive_quality_snapshot(phase, &windows, next), None);
        batch.push(receive_path_changed(&mut phase, &mut windows, true).unwrap());
        for (ssrc, seq) in [(7, 7), (11, 54)] {
            batch.push(packet(&speakers, &mut windows, &mut total, ssrc, seq, next).unwrap());
        }
        finish_receive_step(&batch, &mut windows);
        assert_eq!(receive_quality_snapshot(phase, &windows, next), None,
            "mixed Back batch cannot count as usable post-recovery quality");
        assert!(packet(&speakers, &mut windows, &mut total, 7, 7, next).is_none());
        assert!(packet(&speakers, &mut windows, &mut total, 11, 54, next).is_none());
        assert!(packet(&speakers, &mut windows, &mut total, 11, 53, next).is_some());
        assert_eq!(receive_quality_snapshot(phase, &windows, next), None,
            "late gap correction alone cannot make quality current");

        let begin = batch.len();
        batch.push(packet(&speakers, &mut windows, &mut total, 7, 8, next).unwrap());
        finish_receive_step(&batch[begin..], &mut windows);
        assert_eq!(receive_quality_snapshot(phase, &windows, next),
            Some(LossStats { received: 1, missing: 0 }));
        assert_eq!(total, LossStats { received: 8, missing: 2 });
    }

    #[test]
    fn m49g_roster_duplicate_updates_do_not_refresh_or_erase_quality_deadline() {
        let start = PcmTime {
            monotonic: Instant::now(),
            wall: SystemTime::UNIX_EPOCH + Duration::from_secs(100),
        };
        let mut speakers = Vec::new();
        let mut windows = HashMap::new();
        let mut total = LossStats::default();
        replace_receive_roster(90, &mut speakers, &mut windows, &[7, 11]);
        for seq in [20, 22] {
            assert!(receive_audio_event_at(
                90, &speakers, &mut windows, &mut total, 7, seq, &[1], start,
            ).is_some());
        }
        let almost = tick(start, RECEIVE_QUALITY_IDLE - Duration::from_millis(1));
        let expired = tick(start, RECEIVE_QUALITY_IDLE);
        for update in [&[11, 90, 7, 11][..], &[0, 7, 11, 7][..]] {
            assert_eq!(replace_receive_roster(90, &mut speakers, &mut windows, update),
                ReceiveRosterDelta::default());
            assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, almost),
                Some(LossStats { received: 2, missing: 1 }));
        }
        assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, expired), None);
        assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, almost), None,
            "expired timestamp remains retired even at an older readback");
        assert!(receive_audio_event_at(
            90, &speakers, &mut windows, &mut total, 7, 22, &[1], expired,
        ).is_none());
        assert!(receive_audio_event_at(
            90, &speakers, &mut windows, &mut total, 7, 21, &[1], expired,
        ).is_some());
        assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, expired), None,
            "a late fill is not a new observation");
        assert!(receive_audio_event_at(
            90, &speakers, &mut windows, &mut total, 7, 25, &[1], expired,
        ).is_some());
        assert_eq!(receive_quality_snapshot(LinkPhase::Online, &windows, expired),
            Some(LossStats { received: 1, missing: 0 }));
        assert_eq!(total, LossStats { received: 4, missing: 2 });
    }

}

/// One connection to a voice server.
pub struct Link {
    rtc: Rtc,
    mid: Mid,
    ssrc: Ssrc,
    opus_pt: u8,
    socket: Option<(UdpSocket, SocketAddr)>,
    reached: Reached,
    phase: LinkPhase,
    offer_issued: bool,
    speakers: Vec<u32>,
    receive_window: HashMap<u32, ReceiveWindow>,
    loss_stats: LossStats,
    egress: SendGate,
}

impl Link {
    pub fn new() -> Self {
        let crypto = Arc::new(str0m::crypto::from_feature_flags());
        let mut rtc = Rtc::builder()
            .set_rtp_mode(true)
            .clear_codecs()
            .enable_opus(true, false)
            // What Steam's client speaks.
            .set_dtls_version(DtlsVersion::Dtls12)
            .set_crypto_provider(crypto)
            .build(Instant::now());
        let opus_pt = *rtc.codec_config().find(|p| p.spec().codec == Codec::Opus).expect("Opus was just enabled").pt();
        let mid: Mid = AUDIO_MID.into();
        let mut api = rtc.direct_api();
        api.declare_media(mid, MediaKind::Audio);
        let ssrc = api.new_ssrc();
        api.declare_stream_tx(ssrc, None, mid, None);
        Self {
            rtc, mid, ssrc, opus_pt, socket: None, reached: Reached::Checking,
            phase: LinkPhase::connecting(), offer_issued: false,
            speakers: Vec::new(), receive_window: HashMap::new(), loss_stats: LossStats::default(), egress: SendGate::default(),
        }
    }

    /// The offer to send to the authenticated `WebRTCClient.InitiateWebRTCConnection` service call.
    /// A closed or already negotiated link requires a fresh [Link::rebuild].
    pub fn offer(&mut self) -> String {
        if self.phase == LinkPhase::Closed || self.socket.is_some() {
            return String::new();
        }
        self.offer_issued = true;
        let api = self.rtc.direct_api();
        let creds = api.local_ice_credentials();
        let fingerprint = api.local_dtls_fingerprint().to_string();
        let ssrc: u32 = *self.ssrc;
        let session_id = (ssrc as u64) << 16 | std::process::id() as u64 & 0xffff;
        LocalOffer { session_id, ufrag: creds.ufrag, pwd: creds.pass, fingerprint, opus_pt: self.opus_pt, ssrc }.to_json()
    }

    /// Take the answer received for this generation via authenticated Steam signaling.
    /// A transport is single-use; use [Link::rebuild] and a new answer after terminal loss.
    pub fn apply_answer(&mut self, answer: &Description) -> Result<(), String> {
        if answer.kind != "answer" {
            return Err("expected an answer".into());
        }
        if self.phase == LinkPhase::Closed || !self.offer_issued || self.socket.is_some() {
            return Err("answer requires a fresh offered link".into());
        }
        if matches!(answer.setup, Setup::ActPass) {
            return Err("answer must commit to a DTLS role".into());
        }
        if answer.ufrag.trim().is_empty() || answer.pwd.trim().is_empty() {
            return Err("missing remote ICE credentials".into());
        }
        if !is_sha256_fingerprint(&answer.fingerprint) {
            return Err("invalid SHA-256 DTLS fingerprint".into());
        }
        let fingerprint = answer.fingerprint.parse().map_err(|_: String| "invalid DTLS fingerprint".to_string())?;
        if answer.opus_pt != Some(self.opus_pt) {
            return Err(format!("the server chose audio format {:?}, we offered {}", answer.opus_pt, self.opus_pt));
        }
        let candidates: Vec<Candidate> = answer
            .candidates
            .iter()
            .filter_map(|c| Candidate::from_sdp_string(c).ok())
            .filter(|c| c.proto() == Protocol::Udp && c.addr().is_ipv4())
            .collect();
        let first = candidates.first().ok_or("the server gave no address we can reach")?.addr();

        // Ask the system which of our addresses reaches the server.
        let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| e.to_string())?;
        probe.connect(first).map_err(|e| e.to_string())?;
        let ip: IpAddr = probe.local_addr().map_err(|e| e.to_string())?.ip();
        let socket = UdpSocket::bind((ip, 0)).map_err(|e| e.to_string())?;
        socket.set_write_timeout(Some(Duration::from_millis(10))).map_err(|e| e.to_string())?;
        let local = socket.local_addr().map_err(|e| e.to_string())?;

        let host = Candidate::host(local, "udp").map_err(|e| e.to_string())?;
        self.rtc.add_local_candidate(host);
        for c in candidates {
            self.rtc.add_remote_candidate(c);
        }

        let started = {
            let mut api = self.rtc.direct_api();
            api.set_remote_fingerprint(fingerprint);
            api.set_remote_ice_credentials(str0m::IceCreds { ufrag: answer.ufrag.clone(), pass: answer.pwd.clone() });
            // We made the offer, so we lead the reachability checks.
            api.set_ice_controlling(true);
            // Whoever isn't "active" waits for the other to start the handshake.
            api.start_dtls(answer.setup != Setup::Active)
        };
        if let Err(error) = started {
            self.close();
            return Err(error.to_string());
        }
        self.socket = Some((socket, local));
        self.expect_speakers(&answer.ssrcs);
        Ok(())
    }

    /// Run until the connection is up, or say how far it got.
    pub fn wait_connected(&mut self, timeout: Duration) -> Result<Connected, String> {
        let start = Instant::now();
        let local = self.socket.as_ref().ok_or("no answer applied yet")?.1;
        let mut events = Vec::new();
        loop {
            if self.phase == LinkPhase::Online {
                return Ok(Connected { local, took: start.elapsed() });
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                self.close();
                return Err(self.how_far());
            }
            self.step(remaining.min(Duration::from_millis(50)), &mut events)?;
            events.clear();
        }
    }

    /// Stop media and drop the bound socket. No worker is retained by Link.
    /// Discard this generation (including already delivered external events) on revoke.
    pub fn close(&mut self) {
        self.socket = None;
        self.phase = LinkPhase::Closed;
        self.speakers.clear();
        self.receive_window.clear();
        self.egress.discard();
    }

    /// Rebuild after terminal loss; drops the previous RTC and socket. The caller must
    /// obtain a fresh answer for its new authorized generation before media can flow.
    pub fn rebuild(&mut self) -> String {
        *self = Self::new();
        self.offer()
    }

    /// Lifetime sequence accounting for this transport generation. Not a
    /// current quality indicator; it intentionally preserves old counts.
    pub fn loss_stats(&self) -> LossStats {
        self.loss_stats
    }

    /// Bounded, current inbound quality observation, or None while offline,
    /// silent, newly rebuilt, or awaiting the first fresh forward packet.
    /// A caller displaying current quality must treat None as unknown.
    pub fn recent_loss_stats(&self) -> Option<LossStats> {
        receive_quality_snapshot(self.phase, &self.receive_window, PcmTime::now())
    }

    /// Why a connection that never came up failed.
    pub fn how_far(&self) -> String {
        match self.reached {
            Reached::Checking => "the voice server never replied (UDP may be blocked)".to_string(),
            Reached::Reachable => "the voice server replied, but the encryption handshake didn't finish".to_string(),
        }
    }

    /// The stream number our own audio goes out on.
    pub fn ssrc(&self) -> u32 {
        *self.ssrc
    }

    /// The people we should expect audio from, replacing the last list.
    pub fn expect_speakers(&mut self, ssrcs: &[u32]) {
        if self.phase == LinkPhase::Closed {
            return;
        }
        let change=replace_receive_roster(*self.ssrc,&mut self.speakers,&mut self.receive_window,ssrcs);
        if change.added.is_empty() && change.removed.is_empty(){return;}
        let mut api = self.rtc.direct_api();
        for gone in change.removed {
            api.remove_stream_rx(gone.into());
        }
        for ssrc in change.added {
            api.expect_stream_rx(ssrc.into(), None, self.mid, None);
        }
    }

    /// Queue one Opus packet to send.
    pub fn send_audio(&mut self, seq: u64, time: u32, payload: &[u8]) {
        if self.phase != LinkPhase::Online {
            return;
        }
        let (ssrc, pt) = (self.ssrc, self.opus_pt.into());
        if payload.is_empty() || payload.len()>500 { return; }
        if let Some(stream) = self.rtc.direct_api().stream_tx(&ssrc)
            && self.egress.queue(seq,time,PcmTime::now())
        {
            stream.write_rtp(RtpWrite::new(pt, seq.into(), time, Instant::now(), payload.to_vec()));
        }
    }

    /// Revoke all pending/scheduled/retransmitted audio at the actual wire gate.
    /// Retain the RTC receive and authenticated control channel. No claim is
    /// made that str0m physically erases its opaque buffers; they can drain only
    /// to the deny path, never the UDP socket, even on a later regrant.
    pub fn discard_audio(&mut self) -> Result<(), String> {
        self.egress.discard();
        if self.egress.invalid { return Err("voice media epoch invalid; new transport required".into()); }
        Ok(())
    }

    /// Do one round of network work, waiting at most `max_wait` for a packet.
    pub fn step(&mut self, max_wait: Duration, events: &mut Vec<LinkEvent>) -> Result<(), String> {
        if self.egress.invalid {
            self.close();
            return Err("voice RTP identity exhausted; new transport required".into());
        }
        let (socket, local) = self.socket.take().ok_or("no answer applied yet")?;
        let start = events.len();
        let result = self.step_on(&socket, local, max_wait, events);
        if result.is_ok() {
            finish_receive_step(&events[start..], &mut self.receive_window);
            self.socket = Some((socket, local));
        } else {
            // A failed step cannot publish readiness or media from a retired
            // transport. Leave events from the caller's previous steps alone.
            events.truncate(start);
            self.close();
        }
        result
    }

    fn step_on(&mut self, socket: &UdpSocket, local: SocketAddr, max_wait: Duration, events: &mut Vec<LinkEvent>) -> Result<(), String> {
        let next = self.drain(socket, events)?;
        let now = Instant::now();
        if next <= now {
            self.rtc.handle_input(Input::Timeout(now)).map_err(|e| e.to_string())?;
            self.drain(socket, events)?;
            return Ok(());
        }
        if max_wait.is_zero() {
            return Ok(());
        }
        let wait = next.saturating_duration_since(now).min(max_wait).max(Duration::from_millis(1));
        socket.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
        let mut buf = [0u8; 2000];
        let input = match socket.recv_from(&mut buf) {
            Ok((n, source)) => match (&buf[..n]).try_into() {
                Ok(contents) => Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: local, contents }),
                Err(_) => return Ok(()), // not a packet type this connection uses
            },
            // Windows reports an unreachable port as a reset; keep trying.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset) => Input::Timeout(Instant::now()),
            Err(e) => return Err(e.to_string()),
        };
        if self.rtc.accepts(&input) {
            self.rtc.handle_input(input).map_err(|e| e.to_string())?;
        }
        self.drain(socket, events)?;
        Ok(())
    }

    /// Send what's waiting and note what happened. The library holds one
    /// received packet until polled, so this runs after every input.
    fn drain(&mut self, socket: &UdpSocket, events: &mut Vec<LinkEvent>) -> Result<Instant, String> {
        let deadline = Instant::now() + Duration::from_millis(50);
        for _ in 0..128 {
            if Instant::now() >= deadline { return Err("voice transport drain deadline".into()); }
            match self.rtc.poll_output().map_err(|e| e.to_string())? {
                Output::Timeout(at) => return Ok(at),
                Output::Transmit(t) => {
                    let allowed = self.egress.allow(&t.contents,*self.ssrc,self.opus_pt,
                        self.phase == LinkPhase::Online,PcmTime::now());
                    if allowed && let Err(e) = socket.send_to(&t.contents, t.destination) {
                        tracing::debug!("voice: send failed: {e}");
                    }
                }
                Output::Event(Event::Connected) => {
                    if let Some(event) = self.phase.ready() {
                        events.push(event);
                    }
                }
                Output::Event(Event::IceConnectionStateChange(state)) => {
                    let event = match state {
                        IceConnectionState::Connected | IceConnectionState::Completed => {
                            self.reached = Reached::Reachable;
                            receive_path_changed(&mut self.phase, &mut self.receive_window, true)
                        }
                        IceConnectionState::Disconnected =>
                            receive_path_changed(&mut self.phase, &mut self.receive_window, false),
                        _ => None,
                    };
                    if let Some(event) = event {
                        if event == LinkEvent::Lost {
                            self.egress.discard();
                        }
                        events.push(event);
                    }
                }
                Output::Event(Event::RtpPacket(p)) if self.phase == LinkPhase::Online => {
                    let (ssrc, seq) = (*p.header.ssrc, *p.seq_no);
                    if let Some(audio)=receive_audio_event(*self.ssrc,&self.speakers,
                        &mut self.receive_window,&mut self.loss_stats,ssrc,seq,&p.payload)
                    {
                        events.push(audio);
                    }
                }
                Output::Event(_) => {}
            }
        }
        Err("voice transport drain budget exceeded".into())
    }
}

impl Default for Link {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdp::wrap;
    use std::sync::mpsc;
    use std::thread;

    /// A stand-in for Valve's server on this machine: reads our real offer,
    /// answers in Steam's layout and completes the real handshake over UDP.
    fn fake_server(offer: &str, setup: &str) -> (String, thread::JoinHandle<bool>) {
        let offer = Description::from_json(offer).unwrap();
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let local = socket.local_addr().unwrap();
        let mut rtc = Rtc::builder().set_rtp_mode(true).clear_codecs().enable_opus(true, false).set_dtls_version(DtlsVersion::Dtls12).set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags())).build(Instant::now());
        rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
        let mut api = rtc.direct_api();
        let creds = api.local_ice_credentials();
        let fingerprint = api.local_dtls_fingerprint().to_string();
        api.set_remote_ice_credentials(str0m::IceCreds { ufrag: offer.ufrag, pass: offer.pwd });
        api.set_remote_fingerprint(offer.fingerprint.parse().unwrap());
        api.set_ice_controlling(false);
        api.start_dtls(setup == "active").unwrap();
        let answer = format!(
            "v=0\r\ns=-\r\na=ice-lite\r\nm=audio {port} UDP/TLS/RTP/SAVPF 111\r\na=candidate:1 1 udp 2130706431 127.0.0.1 {port} typ host\r\na=ice-ufrag:{u}\r\na=ice-pwd:{p}\r\na=fingerprint:{fingerprint}\r\na=setup:{setup}\r\na=mid:audio\r\na=rtpmap:111 opus/48000/2\r\na=ssrc:1001 cname:a\r\na=ssrc:2002 cname:b\r\n",
            port = local.port(),
            u = creds.ufrag,
            p = creds.pass,
        );
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut buf = vec![0u8; 2000];
            let mut up = false;
            while Instant::now() < deadline {
                let next = loop {
                    match rtc.poll_output().unwrap() {
                        Output::Timeout(at) => break at,
                        Output::Transmit(t) => {
                            let _ = socket.send_to(&t.contents, t.destination);
                        }
                        Output::Event(Event::Connected) => up = true,
                        Output::Event(_) => {}
                    }
                };
                if up {
                    // Keep answering briefly so the client finishes too.
                    if socket.set_read_timeout(Some(Duration::from_millis(100))).is_ok()
                        && let Ok((n, source)) = socket.recv_from(&mut buf)
                        && let Ok(contents) = (&buf[..n]).try_into()
                    {
                        let _ = rtc.handle_input(Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: local, contents }));
                        continue;
                    }
                    return true;
                }
                let wait = next.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
                socket.set_read_timeout(Some(wait)).unwrap();
                let input = match socket.recv_from(&mut buf) {
                    Ok((n, source)) => match (&buf[..n]).try_into() {
                        Ok(contents) => Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: local, contents }),
                        Err(_) => continue,
                    },
                    Err(_) => Input::Timeout(Instant::now()),
                };
                if rtc.accepts(&input) {
                    rtc.handle_input(input).unwrap();
                }
            }
            up
        });
        (wrap("answer", &answer), server)
    }

    fn connects_when_server_is(setup: &str) {
        let mut link = Link::new();
        let (answer, server) = fake_server(&link.offer(), setup);
        let answer = Description::from_json(&answer).unwrap();
        assert!(answer.ice_lite);
        link.apply_answer(&answer).unwrap();
        let up = link.wait_connected(Duration::from_secs(8)).unwrap();
        assert!(up.local.ip().is_loopback());
        assert!(server.join().unwrap(), "the server side finished too");
    }

    #[test]
    fn connects_when_the_server_waits_for_us() {
        connects_when_server_is("passive");
    }

    #[test]
    fn connects_when_the_server_starts_the_handshake() {
        connects_when_server_is("active");
    }

    #[test]
    fn a_silent_server_is_reported_as_unreachable() {
        let mut link = Link::new();
        let (tx, rx) = mpsc::channel();
        // A socket that receives but never replies.
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = silent.local_addr().unwrap().port();
        let hold = thread::spawn(move || {
            let _ = rx.recv();
            drop(silent);
        });
        let _ = link.offer();
        let answer = format!("m=audio {port} UDP/TLS/RTP/SAVPF 111\r\na=candidate:1 1 udp 2130706431 127.0.0.1 {port} typ host\r\na=ice-ufrag:abcd\r\na=ice-pwd:abcdefghijklmnopqrstuvwx\r\na=fingerprint:sha-256 {fp}\r\na=setup:passive\r\na=rtpmap:111 opus/48000/2\r\n", fp = vec!["AB"; 32].join(":"));
        link.apply_answer(&Description::parse("answer", &answer).unwrap()).unwrap();
        let err = link.wait_connected(Duration::from_millis(600)).unwrap_err();
        assert!(err.contains("never replied"), "{err}");
        tx.send(()).unwrap();
        hold.join().unwrap();
    }

    #[test]
    fn refuses_unusable_answers_before_opening_a_socket() {
        let mut link = Link::new();
        let mut answer = Description::from_json(&link.offer()).unwrap();
        answer.kind = "answer".into();
        assert!(link.apply_answer(&answer).unwrap_err().contains("DTLS role"));
        answer.setup = Setup::Passive;
        answer.fingerprint.clear();
        assert!(link.apply_answer(&answer).unwrap_err().contains("fingerprint"));
        assert!(link.socket.is_none());
    }

    #[test]
    fn w37_first_ready_while_offline_waits_for_the_same_path_to_recover() {
        let mut phase = LinkPhase::connecting();
        assert_eq!(phase.path_changed(true), None, "reachability alone is not readiness");
        assert_eq!(phase.path_changed(false), None, "initial setup was never published");
        assert_eq!(phase.ready(), None, "late readiness must not publish an offline link");
        assert_eq!(phase.path_changed(false), None);
        assert_eq!(phase.path_changed(true), Some(LinkEvent::Connected));
        assert_eq!(phase.ready(), None);
        assert_eq!(phase.path_changed(true), None);
        assert_eq!(phase.path_changed(false), Some(LinkEvent::Lost));
        assert_eq!(phase.ready(), None, "a readiness callback is not a recovery");
        assert_eq!(phase.path_changed(true), Some(LinkEvent::Back));
        assert_eq!(phase.path_changed(true), None);
    }

    #[test]
    fn w37_close_before_readiness_is_terminal_and_redial_is_independent() {
        let mut retired = LinkPhase::connecting();
        assert_eq!(retired.path_changed(false), None);
        assert_eq!(retired.ready(), None);
        retired = LinkPhase::Closed;
        let mut next = LinkPhase::connecting();
        assert_eq!(retired.ready(), None);
        assert_eq!(retired.path_changed(true), None);
        assert_eq!(retired, LinkPhase::Closed);
        assert_eq!(next.path_changed(true), None);
        assert_eq!(next.ready(), Some(LinkEvent::Connected));
    }

    #[test]
    fn rebuild_replaces_the_offered_identity_and_resets_loss_stats() {
        let mut link = Link::new();
        let before = Description::from_json(&link.offer()).unwrap();
        link.loss_stats.received = 9;
        link.phase = LinkPhase::Online;
        let own = link.ssrc();
        let remote = if own == 7 { 11 } else { 7 };
        link.expect_speakers(&[remote]);
        assert!(receive_audio_event(own, &link.speakers, &mut link.receive_window,
            &mut link.loss_stats, remote, 1, &[1]).is_some());
        assert!(link.recent_loss_stats().is_some());
        link.close();
        assert_eq!(link.recent_loss_stats(), None);
        assert!(link.offer().is_empty());
        assert!(link.socket.is_none());
        let after = Description::from_json(&link.rebuild()).unwrap();
        assert!(after.ufrag != before.ufrag || after.pwd != before.pwd);
        assert!(link.socket.is_none());
        assert_eq!(link.loss_stats(), LossStats::default());
        assert_eq!(link.recent_loss_stats(), None);
    }

    #[test]
    fn w31_receive_transport_normalizes_table_and_gates_statistics_and_audio_together(){
        let own=90;
        let mut speakers=Vec::new();
        let mut windows=HashMap::new();
        let mut stats=LossStats::default();
        let payload=[3,5,7]; // opaque fixture bytes, never played or transmitted
        for ssrc in [0,own,7]{
            assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,ssrc,1,&payload).is_none());
        }
        assert_eq!(stats,LossStats::default());
        assert!(windows.is_empty());
        assert_eq!(replace_receive_roster(own,&mut speakers,&mut windows,&[0,own,11,7,11,7,0]),
            ReceiveRosterDelta{added:vec![7,11],removed:vec![]});
        assert_eq!(speakers,vec![7,11]);
        for ssrc in [0,own,63]{
            assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,ssrc,10,&payload).is_none());
        }
        assert!(windows.is_empty());
        assert_eq!(stats,LossStats::default());
        assert_eq!(receive_audio_event(own,&speakers,&mut windows,&mut stats,7,10,&payload),
            Some(LinkEvent::Audio{ssrc:7,seq:10,payload:payload.to_vec()}));
        assert_eq!(stats,LossStats{received:1,missing:0});
        assert_eq!(windows.get(&7).unwrap().highest,Some(10));
        assert!(!windows.contains_key(&11));
    }

    #[test]
    fn w31_receive_same_roster_and_retained_member_keep_existing_loss_window(){
        let own=90;
        let mut speakers=Vec::new();
        let mut windows=HashMap::new();
        let mut stats=LossStats::default();
        let payload=[1];
        let first=replace_receive_roster(own,&mut speakers,&mut windows,&[11,7]);
        assert_eq!(first.added,vec![7,11]);
        for (ssrc,seq) in [(7,10),(7,12),(11,50)]{
            assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,ssrc,seq,&payload).is_some());
        }
        assert_eq!(stats,LossStats{received:3,missing:1});
        let same=replace_receive_roster(own,&mut speakers,&mut windows,&[11,own,7,11,0]);
        assert_eq!(same,ReceiveRosterDelta::default(),"unchanged set must not re-register");
        assert_eq!(windows.get(&7).unwrap().highest,Some(12));
        assert_eq!(windows.get(&11).unwrap().highest,Some(50));
        assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,7,11,&payload).is_some());
        assert_eq!(stats,LossStats{received:4,missing:0});
        let delta=replace_receive_roster(own,&mut speakers,&mut windows,&[13,11]);
        assert_eq!(delta,ReceiveRosterDelta{added:vec![13],removed:vec![7]});
        assert!(!windows.contains_key(&7));
        assert_eq!(windows.get(&11).unwrap().highest,Some(50));
        assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,7,13,&payload).is_none());
        assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,11,52,&payload).is_some());
        assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,13,9000,&payload).is_some());
        assert_eq!(stats,LossStats{received:6,missing:1});
        assert_eq!(windows.get(&13).unwrap().highest,Some(9000),"new member's first packet has no fabricated gap");
    }

    #[test]
    fn w31_receive_late_batch_is_rejected_after_removal_and_readd_starts_fresh(){
        let own=90;
        let mut speakers=Vec::new();
        let mut windows=HashMap::new();
        let mut stats=LossStats::default();
        let payload=[2];
        replace_receive_roster(own,&mut speakers,&mut windows,&[7]);
        let old_batch=[100,102].into_iter().filter_map(|seq|
            receive_audio_event(own,&speakers,&mut windows,&mut stats,7,seq,&payload)).collect::<Vec<_>>();
        assert_eq!(old_batch.len(),2);
        assert_eq!(stats,LossStats{received:2,missing:1});
        // Previously delivered batch remains the engine's versioned input;
        // the transport must deny every subsequent arrival from a removed
        // numeric SSRC, including a late packet that would fill an old gap.
        assert_eq!(replace_receive_roster(own,&mut speakers,&mut windows,&[11]),
            ReceiveRosterDelta{added:vec![11],removed:vec![7]});
        assert!(windows.is_empty());
        let late=[101,103,99].into_iter().filter_map(|seq|
            receive_audio_event(own,&speakers,&mut windows,&mut stats,7,seq,&payload)).collect::<Vec<_>>();
        assert!(late.is_empty());
        assert_eq!(stats,LossStats{received:2,missing:1});
        assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,11,7,&payload).is_some());
        replace_receive_roster(own,&mut speakers,&mut windows,&[7]);
        assert!(windows.is_empty());
        // Same numeric SSRC admitted by the new roster gets a fresh numeric
        // window. We cannot assert the wire packet's account identity.
        assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,7,101,&payload).is_some());
        assert_eq!(windows.get(&7).unwrap().highest,Some(101));
        assert_eq!(stats,LossStats{received:4,missing:1});
        assert_eq!(replace_receive_roster(own,&mut speakers,&mut windows,&[0,own]),
            ReceiveRosterDelta{added:vec![],removed:vec![7]});
        assert!(windows.is_empty());
        assert!(speakers.is_empty());
        assert!(receive_audio_event(own,&speakers,&mut windows,&mut stats,7,102,&payload).is_none());
        assert_eq!(stats,LossStats{received:4,missing:1});
    }

    #[test]
    fn receive_emits_one_event_per_extended_sequence_inside_the_window() {
        let mut windows = HashMap::new();
        let mut stats = LossStats::default();
        let mut arrived = Vec::new();
        for seq in [
            65_534, 65_533, 65_533, 65_534, 65_537, 65_535, 65_535, 65_536, 65_601, 65_537,
            65_538, 65_538,
        ] {
            if let Some(LinkEvent::Audio { seq, .. }) =
                receive_audio_event(90, &[7], &mut windows, &mut stats, 7, seq, &[3])
            {
                arrived.push(seq);
            }
        }
        // Reorder before the first observation, across wrap, and at the
        // last recoverable gap, but never revisit an emitted or stale frame.
        assert_eq!(
            arrived,
            [65_534, 65_533, 65_537, 65_535, 65_536, 65_601, 65_538]
        );
        assert_eq!(stats, LossStats { received: 6, missing: 62 });
    }

    #[test]
    fn receive_rejects_invalid_payload_before_reserving_a_sequence() {
        let mut windows = HashMap::new();
        let mut stats = LossStats::default();
        let oversized = vec![0; MAX_PACKET_BYTES + 1];
        for (seq, payload) in [(10, &[][..]), (10, &oversized[..]), (u64::MAX, &[1][..])] {
            assert!(receive_audio_event(90, &[7], &mut windows, &mut stats, 7, seq, payload).is_none());
        }
        assert!(windows.is_empty());
        assert_eq!(stats, LossStats::default());
        let largest = vec![1; MAX_PACKET_BYTES];
        assert!(receive_audio_event(90, &[7], &mut windows, &mut stats, 7, 10, &largest).is_some());
        assert!(receive_audio_event(90, &[7], &mut windows, &mut stats, 7, 12, &[1]).is_some());
        assert!(receive_audio_event(90, &[7], &mut windows, &mut stats, 7, 11, &[]).is_none());
        assert_eq!(stats, LossStats { received: 2, missing: 1 });
        assert!(receive_audio_event(90, &[7], &mut windows, &mut stats, 7, 11, &[1]).is_some());
        assert_eq!(stats, LossStats { received: 3, missing: 0 });
    }

    #[test]
    fn receive_readded_slot_gets_fresh_admission_and_keeps_retained_peer() {
        let mut speakers = Vec::new();
        let mut windows = HashMap::new();
        let mut stats = LossStats::default();
        replace_receive_roster(90, &mut speakers, &mut windows, &[7, 11]);
        for (ssrc, seq) in [(7, 99), (7, 101), (11, 31), (11, 33)] {
            assert!(receive_audio_event(90, &speakers, &mut windows, &mut stats, ssrc, seq, &[1]).is_some());
        }
        replace_receive_roster(90, &mut speakers, &mut windows, &[11]);
        assert!(receive_audio_event(90, &speakers, &mut windows, &mut stats, 7, 100, &[1]).is_none());
        replace_receive_roster(90, &mut speakers, &mut windows, &[11, 7, 11]);
        // Under the new registration the first sequence cannot inherit
        // the retired member's pending gaps or duplicate filter.
        assert!(receive_audio_event(90, &speakers, &mut windows, &mut stats, 7, 101, &[2]).is_some());
        assert!(receive_audio_event(90, &speakers, &mut windows, &mut stats, 7, 101, &[2]).is_none());
        assert!(receive_audio_event(90, &speakers, &mut windows, &mut stats, 11, 33, &[1]).is_none());
        assert_eq!(stats, LossStats { received: 5, missing: 2 });
        assert!(receive_audio_event(90, &speakers, &mut windows, &mut stats, 11, 32, &[1]).is_some());
        assert_eq!(stats, LossStats { received: 6, missing: 1 });
    }

    #[test]
    fn loss_window_handles_gaps_reordering_duplicates_and_wrap() {
        let mut w = ReceiveWindow::default();
        let mut stats = LossStats::default();
        for seq in [65_534, 65_537, 65_535, 65_535, 65_536] {
            w.observe(seq, &mut stats);
        }
        assert_eq!(stats, LossStats { received: 4, missing: 0 });
        w.observe(65_620, &mut stats);
        w.observe(65_619, &mut stats);
        assert_eq!(stats, LossStats { received: 6, missing: 81 });
    }

    #[test]
    fn refuses_something_that_is_not_an_answer() {
        let mut link = Link::new();
        let offer = Description::from_json(&link.offer()).unwrap();
        assert!(link.apply_answer(&offer).unwrap_err().contains("expected an answer"));
    }
}
