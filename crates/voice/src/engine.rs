// SPDX-License-Identifier: MIT
// Ported from SteamInRust (0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8). Original license follows.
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

//! Call-local audio with independent user consent, call membership and PTT.
//! Engine creation, playback, settings, device selection and network STUN/DTLS
//! alone can never open input. The client binds each Engine to one authorized
//! account/connection epoch/call target+generation before granting capture.

use crate::audio::{Backend, DeviceRoute, OutputRetirement, PcmTime, Pull, Stream, System, input_cancelled};
use crate::codec::{Encoder, FRAME};
use crate::input_processing::{DuplexFilters, InputProcessingConfig, InputProcessor, PLAYED_WINDOW};
pub use crate::input_processing::DuplexConfig;
use crate::link::{Link, LinkEvent};
use crate::mix::{Mixer, TALKING_HOLD};
use crate::ptt;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{self, Receiver, Sender as ControlSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const LOST_TIMEOUT: Duration = Duration::from_secs(15);
const TALKING_LEVEL: f32 = 0.012;
const QUEUE_FRAMES: usize = 2;
// A bounded frame count is not a latency bound when the worker is stalled.
// Match the native PipeWire continuity budget at this independent queue edge.
const CAPTURE_QUEUE_MAX_AGE: Duration = Duration::from_millis(250);
const OUTPUT_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_millis(600),
    Duration::from_secs(2),
];
const OUTPUT_RETRY_REARM: Duration = Duration::from_secs(8);
// An unplugged private sink can remain absent far longer than the initial
// retry window. Watch only while the current call has no output. Each
// distinct, verified graph identity earns at most one additional budget.
const OUTPUT_ROUTE_WATCH_PERIOD: Duration=Duration::from_secs(3);
const OUTPUT_ROUTE_WATCH_LIMIT:usize=4;
pub const ME: u32 = 0;

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub input: Option<String>,
    pub output: Option<String>,
    pub input_gain: f32,
    pub output_gain: f32,
    pub muted: bool,
    pub deaf: bool,
    pub push_to_talk: Option<String>,
}
impl Default for EngineConfig {
    fn default() -> Self {
        Self { input: None, output: None, input_gain: 1.0, output_gain: 1.0,
            muted: true, deaf: false, push_to_talk: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    Connected,
    /// Ordered transport edges, including when capture was never enabled.
    MediaLost,
    /// Receive-only recovery; a previous microphone grant never comes back.
    MediaBack,
    InputDeviceApplied { request: u64, selection: Option<String>, result: Result<Option<DeviceRoute>, String> },
    /// Actual matching pinned capture opened/closed under one current permit.
    InputCaptureOpened(InputCaptureProof),
    InputCaptureClosed(InputCaptureProof),
    /// A failed grant can only fault the same originating capture context.
    InputCaptureFault { context: InputCaptureContext, reason: String },
    OutputDeviceApplied { request: u64, selection: Option<String>, result: Result<Option<DeviceRoute>, String> },
    NoMic(String),
    NoSpeakers(String),
    Talking(Vec<u32>),
    /// Scoped speaker identity snapshots. Each tuple is (who,revision,ssrc);
    /// active is a subset of the full roster from the same mixer lock.
    TalkingScoped {
        generation: TalkingGeneration,
        roster: Vec<(u64, u64, u32)>,
        active: Vec<(u64, u64, u32)>,
        me: bool,
    },
    Failed(String),
}
/// Must post events without synchronously calling back into Engine control methods.
pub type OnEvent = Box<dyn Fn(EngineEvent) + Send>;
/// Wake the actor after mixer ownership changes; carries no device or Settings
/// ticket. Only the originating engine's live gate can supply a playback proof.
pub type OnOutputChanged = Box<dyn Fn() + Send>;

/// In-process evidence for one sampled activity snapshot, not authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TalkingGeneration {
    pub capture_generation: u64,
    pub key_epoch: u64,
    pub receive_revision: u64,
    pub capture_live: bool,
}

/// Origin captured at the actor's explicit grant. None of these identities
/// grants capture by itself: the current local Gate and physical key do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputCaptureContext {
    pub call: ptt::PadCall,
    pub setup: u64,
    pub settings_revision: u64,
    pub capture_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputCaptureProof {
    pub context: InputCaptureContext,
    pub permission_generation: u64,
    pub key_epoch: u64,
    pub route: DeviceRoute,
}

impl InputCaptureProof {
    fn permit(&self) -> Permit {
        Permit { generation: self.permission_generation, key_epoch: self.key_epoch }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Permit {
    generation: u64,
    key_epoch: u64,
}

/// Backend-only contract, never exposed to the client or network decoder.
/// Only a presentation monitor tied to this sink activation may implement
/// this. try_copy must be bounded, nonblocking and use only a previously
/// recorded, contiguous post-fader 48 kHz mono window acknowledged by the
/// actual sink with a playback timebase (no acoustic instrumentation required),
/// aligned to the acquisition time. Pull, pipe write, pulse and route liveness
/// are not presentation receipts. No callback may retain the microphone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PresentedScope {
    pub(crate) capture: InputCaptureContext,
    pub(crate) permission: u64,
    pub(crate) key_epoch: u64,
    pub(crate) input_device: (u64, u64),
    pub(crate) output_device: (u64, u64),
    pub(crate) output_generation: u64,
    pub(crate) receive_revision: u64,
    pub(crate) tap_generation: u64,
    pub(crate) selection: u64,
}
#[derive(Clone, Copy)]
pub(crate) struct Presentation {
    // Origin as recorded by the presenting backend, not a stamp created from
    // the request at read time. sequence is strictly increasing per origin.
    pub(crate) origin: PresentedScope,
    pub(crate) sequence: u64,
    pub(crate) window_ended: PcmTime,
}
pub(crate) trait PresentedReference: Send + Sync {
    /// Called only on the engine control thread with its existing live
    /// capture/receive/route scope, before the producer collects a window.
    /// Existing test/manual source integrations need not implement this hook.
    fn arm_scope(&self, _origin: PresentedScope) -> bool { false }

    /// Nonblocking, idempotent cutoff: clear transient windows; no I/O, waits
    /// or engine reentry. Old in-flight windows cannot be published thereafter.
    fn discard(&self);
    /// Permanently retire this stream-owned source, not another activation.
    fn retire_source(&self) { self.discard(); }
    /// Recheck after filter work and before applied readback. The sink can
    /// cut its playback clock without granting a new capture/output scope.
    fn receipt_current(&self, _origin: PresentedScope, _sequence: u64) -> bool { true }
    fn try_copy(
        &self,
        origin: PresentedScope,
        captured: PcmTime,
        into: &mut [f32; PLAYED_WINDOW],
    ) -> Option<Presentation>;
}

const MATCH_AGE: Duration = Duration::from_millis(60);
const RECEIPT_AGE: Duration = Duration::from_millis(100);

fn timely(later: PcmTime, earlier: PcmTime, max: Duration) -> bool {
    let Some(a) = later.monotonic.checked_duration_since(earlier.monotonic) else {
        return false;
    };
    let Ok(b) = later.wall.duration_since(earlier.wall) else {
        return false;
    };
    a < max && b < max && a.abs_diff(b) < Duration::from_millis(5)
}

/// A revalidated, recent *capture-frame* result, not an output-device claim.
/// False means that effect cannot be attested for the current frame/route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DuplexReadback {
    pub selected: DuplexConfig,
    pub echo_applied: bool,
    pub noise_applied: bool,
}

#[derive(Default)]
struct LiveDuplex {
    config: DuplexConfig,
    selection: u64,
    filters: DuplexFilters,
    // Only the sink's nonblocking discard hook, not its lifetime or PCM.
    observer: Option<std::sync::Weak<dyn PresentedReference>>,
    last_capture: Option<(Permit, PcmTime)>,
    reference: Option<(PresentedScope, u64, PcmTime)>,
    noise_applied: bool,
    echo_applied: bool,
}

impl LiveDuplex {
    fn clear_history(&mut self) {
        if let Some(source) = self.observer.take().and_then(|x| x.upgrade()) {
            source.discard();
        }
        // Keep the scalar replay watermark across temporary holes; never PCM.
        self.echo_applied = false;
        self.filters = DuplexFilters::default();
        self.last_capture = None;
        self.noise_applied = false;
    }
    fn configure(&mut self, config: DuplexConfig) -> bool {
        if self.config == config {
            return true;
        }
        let Some(next) = self.selection.checked_add(1) else {
            self.config = DuplexConfig::default();
            self.clear_history();
            return false;
        };
        self.selection = next;
        self.reference = None;
        self.clear_history();
        self.config = config;
        true
    }
}

fn with_presented_source<R>(
    shared: &Shared,
    input: &InputCaptureProof,
    selection: u64,
    use_source: impl FnOnce(PresentedScope, &Arc<dyn PresentedReference>) -> R,
) -> Option<R> {
    // Audio callback order stays output -> receive. Never wait for the
    // callback/roster just to obtain an optional echo reference.
    let output = shared.output.try_lock().ok()?;
    let rx = shared.receive.try_lock().ok()?;
    let generation = member_output(shared, &output, &rx, input.context.call)?;
    let active = output.active.as_ref()?;
    let source = active.presented.as_ref()?;
    let scope = PresentedScope {
        capture: input.context,
        permission: input.permission_generation,
        key_epoch: input.key_epoch,
        input_device: (input.route.serial, input.route.instance),
        output_device: (active.route.serial, active.route.instance),
        output_generation: generation,
        receive_revision: rx.version,
        tap_generation: active.tap_generation,
        selection,
    };
    Some(use_source(scope, source))
}

fn process_duplex(shared: &Shared, gate: &Gate, c: &Capture, frame: &mut CapturedFrame, gain: f32) {
    let mut dsp = gate.duplex.borrow_mut();
    if dsp.config == DuplexConfig::default() {
        return;
    }
    // Caller already holds gate + lifetime + physical key and rechecked
    // capture_fault/permit. No generic grant or unpinned microphone may enter.
    let Some(input) = c.proof.as_ref().filter(|p| {
        p.permit() == c.permit
            && gate.duplex_call == Some(p.context.call)
            && gate.capture_context == Some(p.context)
            && gate.input_route.as_ref() == Some(&p.route)
            && gate
                .live_capture
                .as_ref()
                .is_some_and(|live| live.proof == **p)
    }) else {
        dsp.clear_history();
        return;
    };
    process_bound_frame(shared, input, &mut dsp, frame, gain, PcmTime::now);
}

fn process_bound_frame(
    shared: &Shared,
    input: &InputCaptureProof,
    dsp: &mut LiveDuplex,
    frame: &mut CapturedFrame,
    gain: f32,
    clock: impl Fn() -> PcmTime,
) {
    let now = clock();
    if gain <= 0.0
        || !timely(now, frame.captured_at, RECEIPT_AGE)
        || !frame.pcm.iter().all(|v| v.is_finite() && v.abs() <= 1.0)
    {
        dsp.clear_history();
        return;
    }
    if dsp.last_capture.is_some_and(|(permit, at)| {
        permit == input.permit() && frame.captured_at.monotonic <= at.monotonic
    }) {
        dsp.echo_applied = false;
        dsp.noise_applied = false;
        return;
    }
    let mut original = frame.pcm;
    if dsp.last_capture.is_some_and(|(permit, at)| {
        permit != input.permit() || !timely(frame.captured_at, at, RECEIPT_AGE)
    }) {
        dsp.clear_history();
    }
    dsp.last_capture = Some((input.permit(), frame.captured_at));
    dsp.echo_applied = false;
    if dsp.config.echo_cancellation {
        // Scratch lives for this call only. A backend without observed
        // presentation has no reader, no sample handoff and cannot report AEC.
        let selected = dsp.selection;
        // Unwritten samples must not become invented digital silence.
        let mut played = [f32::NAN; PLAYED_WINDOW];
        let receipt = with_presented_source(shared, input, selected, |scope, source| {
            source
                .try_copy(scope, frame.captured_at, &mut played)
                .filter(|r| {
                    r.origin == scope
                        && r.sequence != 0
                        && timely(frame.captured_at, r.window_ended, MATCH_AGE)
                })
        })
        .flatten();
        if let Some(r) = receipt {
            let discontinuous = dsp.reference.is_some_and(|(old, seq, t)| {
                old != r.origin
                    || seq.checked_add(1) != Some(r.sequence)
                    || !timely(r.window_ended, t, MATCH_AGE)
            });
            let replay = dsp.reference.is_some_and(|(old, seq, t)| {
                old == r.origin && (r.sequence <= seq || r.window_ended.monotonic <= t.monotonic)
            });
            if discontinuous {
                dsp.filters.clear_echo();
            }
            if !replay && played.iter().all(|v| v.is_finite() && v.abs() <= 1.0) {
                let mut trial = frame.pcm;
                let applied = dsp.filters.echo(&mut trial, &played);
                // Don't hold speaker/mixer locks through FIR work, but do fence
                // the commit against a replaced stream or changed mix.
                let current = with_presented_source(shared, input, selected, |scope, source| {
                    if scope != r.origin || !source.receipt_current(scope,r.sequence) {
                        return false;
                    }
                    if applied {
                        frame.pcm = trial;
                    }
                    true
                })
                .unwrap_or(false);
                if current {
                    dsp.reference = Some((r.origin, r.sequence, r.window_ended));
                    dsp.echo_applied = applied;
                } else {
                    dsp.filters.clear_echo();
                }
                trial.fill(0.0);
            } else {
                dsp.filters.clear_echo();
            }
        } else {
            // Clear path coefficients immediately on a gap. Keep the scalar
            // anti-replay watermark until a different origin and sequence arrive.
            dsp.filters.clear_echo();
        }
        played.fill(0.0);
    }
    dsp.noise_applied = dsp.config.noise_suppression && dsp.filters.noise(&mut frame.pcm);
    if !timely(clock(), frame.captured_at, RECEIPT_AGE) {
        frame.pcm = original;
        dsp.clear_history();
    }
    original.fill(0.0);
}

struct Gate {
    stop: bool,
    consent: bool,
    pad_scope:Option<ptt::PadCall>,
    joined: bool,
    connected: bool,
    muted: bool,
    generation: u64,
    // A mute or new PTT press retires media, not the explicit grant. An
    // observed fault still owns that grant, but never a replacement grant.
    consent_generation: u64,
    key: Option<String>,
    input: Option<String>,
    input_route: Option<DeviceRoute>,
    input_checked: bool,
    input_selection: u64,
    input_pending: bool,
    capture_context: Option<InputCaptureContext>,
    lost_capture_context: Option<InputCaptureContext>,
    last_capture_context: Option<InputCaptureContext>,
    live_capture: Option<LiveCapture>,
    duplex: std::cell::RefCell<LiveDuplex>,
    duplex_call: Option<ptt::PadCall>,
}
impl Gate {
    fn new(config: &EngineConfig) -> Self {
        Self { stop: false, consent: false, pad_scope:None, joined: false, connected: false,
            muted: config.muted, generation: 1, consent_generation: 0,
            key: config.push_to_talk.clone(), input: config.input.clone(),
            input_route: None, input_checked: false, input_selection: 0, input_pending: false,
            capture_context: None, lost_capture_context: None, last_capture_context: None, live_capture: None, duplex: Default::default(), duplex_call: None }
    }
    fn cut(&mut self) {
        let dsp = self.duplex.get_mut();
        dsp.reference=None;
        dsp.clear_history();
        dsp.configure(DuplexConfig::default());
        self.generation = self.generation.wrapping_add(1);
        self.live_capture = None;
    }
    fn permit(&self, key: ptt::KeyState) -> Option<Permit> {
        let binding_ok = !self.key.as_deref().is_some_and(|k|ptt::PAD_KEYS.contains(&k))
            || (self.pad_scope.is_some() && key.pad_call==self.pad_scope);
        (binding_ok && !self.stop && !self.input_pending && self.consent && self.joined && self.connected && !self.muted && key.down)
            .then_some(Permit { generation: self.generation, key_epoch: key.epoch })
    }
    fn current(&self) -> Option<Permit> {
        ptt::with_key(self.key.as_deref(), |key| self.permit(key))
    }
    fn retire_input_selection(&mut self) {
        if self.input_pending {
            self.input_pending=false;
            // A cancelled pending selection cannot be mistaken for the
            // committed device; even if the next request arrives immediately.
            if let Some(next)=self.input_selection.checked_add(1) { self.input_selection=next; }
        }
    }
    fn revoke(&mut self) {
        self.consent = false;
        self.capture_context = None;
        self.pad_scope=None;
        self.joined = false;
        self.muted = true;
        self.cut();
    }
}

/// Evidence of the latest configuration installed in a particular worker.
/// Replacing it, terminating the worker or retiring the engine invalidates it.
pub struct InputProcessingReadback {
    owner: std::sync::Weak<Shared>,
    installed: std::sync::Weak<InputProcessingConfig>,
}

impl InputProcessingReadback {
    pub fn current_for(&self, engine: &Engine) -> Option<InputProcessingConfig> {
        if !self.owner.ptr_eq(&Arc::downgrade(&engine.shared))
            || engine.shared.retired.load(Ordering::Acquire) { return None; }
        self.installed.upgrade().map(|current| *current)
    }
}

type ProcessingReply = Box<dyn FnOnce(InputProcessingReadback) + Send>;

enum Control {
    InputGain(f32),
    InputProcessing(InputProcessingConfig, Option<ProcessingReply>),
    VerifyMember(MemberMixReadback, Box<dyn FnOnce(bool) + Send>),
    Input { selection: u64, request: Option<u64>, device: Option<String> },
    Output(OutputRequest),
    Barrier(ControlSender<()>),
}

/// One authenticated remote binding. A numeric SSRC is not a participant identity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReceiveMember {
    pub who: u64,
    pub revision: u64,
    pub ssrc: u32,
    pub gain: f32,
    pub muted: bool,
}

impl ReceiveMember {
    fn same_stream(&self, other: &Self) -> bool {
        (self.who, self.revision, self.ssrc) == (other.who, other.revision, other.ssrc)
    }
}

/// A receipt belongs to an exact output activation, worker and member mix
/// incarnation. An unrelated participant's control is not part of its proof.
#[derive(Clone)]
pub struct MemberMixReadback {
    owner: std::sync::Weak<Shared>,
    call: ptt::PadCall,
    output: u64,
    lease: std::sync::Weak<()>,
    before: ReceiveMember,
    after: ReceiveMember,
}

impl MemberMixReadback {
    fn read<R>(&self, shared: &Arc<Shared>, accept: impl FnOnce() -> R) -> Option<R> {
        if !self.owner.ptr_eq(&Arc::downgrade(shared)) { return None; }
        let out = shared.output.lock().unwrap_or_else(|p| p.into_inner());
        let rx = shared.receive.lock().unwrap_or_else(|p| p.into_inner());
        (member_output(shared, &out, &rx, self.call) == Some(self.output)
            && rx.mix.owns_member_controls(self.after.ssrc, &self.lease) == Some(true)
            && rx.has_member_controls(self.after)).then(accept)
    }

    /// Keep acceptance of the actor's small in-memory field under the same
    /// fence as the worker's physical output. No external work in the closure.
    pub fn with_current<R>(&self, engine: &Engine, accept: impl FnOnce() -> R) -> Option<R> {
        self.read(&engine.shared, accept)
    }

    /// No queued worker mutation can run after this: the worker only reads.
    /// Restore just the uncommitted field, only on the original worker and
    /// member incarnation. Leave a newer roster, master and peers unchanged.
    pub fn withdraw(&self) {
        let Some(shared) = self.owner.upgrade() else { return; };
        shared.revise_receive(|rx| {
            if shared.retired.load(Ordering::Acquire) || rx.scope != Some(self.call)
                || rx.mix.owns_member_controls(self.after.ssrc, &self.lease) == Some(false) { return; }
            let mut members = rx.members.clone();
            let Some(m) = members.iter_mut().find(|m| m.same_stream(&self.after)) else { return; };
            if self.before.gain != self.after.gain && m.gain == self.after.gain {
                m.gain = self.before.gain;
            }
            if self.before.muted != self.after.muted && m.muted == self.after.muted {
                m.muted = self.before.muted;
            }
            rx.replace(members);
        });
    }
}

fn member_output(shared: &Shared, out: &OutputGate, rx: &ReceivePolicy, call: ptt::PadCall) -> Option<u64> {
    if !call.valid() || rx.scope != Some(call) || shared.retired.load(Ordering::Acquire)
        || !out.media_online || out.stopped || !rx.output_ready || rx.mix.silenced() { return None; }
    out.active.as_ref().filter(|a| a.retirement.is_live()).map(|a| a.generation)
}

// A global version still describes each publication and every output cut.
// For ingress only, the contiguous interval since this exact membership
// and personal audio policy began is the narrower proof. Neither a reused
// SSRC nor a mute/unmute ABA nor an output/transport ABA spans its old epoch.
#[derive(Clone, Copy)]
struct ReceiveEpoch {
    identity_since: u64,
    policy_since: u64,
}

struct ReceivePolicy {
    scope: Option<ptt::PadCall>,
    version: u64,
    receive_epochs: HashMap<u32, ReceiveEpoch>,
    members: Vec<ReceiveMember>,
    output_ready: bool,
    mix: Mixer,
}

impl ReceivePolicy {
    // Synchronized with Mixer::push and the actual device pull. A replacement
    // cannot inherit old PCM, decoder state, gain or personal mute by SSRC.
    fn has_member_controls(&self, member: ReceiveMember) -> bool {
        self.members.contains(&member)
            && self.mix.member_controls(member.ssrc) == Some((member.gain, member.muted))
    }

    fn replace(&mut self, mut next: Vec<ReceiveMember>) -> bool {
        let count = next.len();
        next.sort_unstable_by_key(|m| m.ssrc);
        let mut exact = next.iter().all(|m|
            m.gain.is_finite() && (0.0..=4.0).contains(&m.gain));
        // Mirror the mixer's 64-entry bound. Never admit a stream whose
        // controls could be silently refused by its bounded maps.
        if next.iter().any(|m| m.ssrc == 0 || m.who == 0 || m.revision == 0)
            || next.windows(2).any(|p| p[0].ssrc == p[1].ssrc) {
            next.clear();
            exact = false;
        }
        let mut people = std::collections::HashSet::new();
        if next.iter().any(|m| !people.insert(m.who)) { next.clear(); exact = false; }
        next.truncate(64);
        for m in &mut next { m.gain = finite_gain(m.gain); }
        exact &= next.len() == count;
        if next == self.members { return exact; }
        if !self.bump_version() { return false; }
        // Keep the sequence floor of the SAME authenticated stream across
        // mute/zero gain. Mixer::set_muted/set_gain discard queued and decoded
        // audio synchronously. Dropping the Speaker here would also drop its
        // replay floor and permit old packets to sound after unmute.
        let retained: Vec<_> = next.iter().filter(|m| self.members.iter().any(|o|
            o.same_stream(m)))
            .map(|m| m.ssrc).collect();
        self.mix.retain(&retained);
        let mut epochs = HashMap::with_capacity(next.len());
        for m in &next {
            let mut epoch = ReceiveEpoch { identity_since: self.version, policy_since: self.version };
            if let Some(prior) = self.members.iter().find(|old| old.same_stream(m))
                && let Some(previous) = self.receive_epochs.get(&m.ssrc) {
                epoch = *previous;
                if prior.muted != m.muted || (prior.gain == 0.0) != (m.gain == 0.0) {
                    epoch.policy_since = self.version;
                }
            }
            epochs.insert(m.ssrc, epoch);
            self.mix.set_gain(m.ssrc, m.gain);
            self.mix.set_muted(m.ssrc, m.muted);
        }
        self.receive_epochs = epochs;
        self.members = next;
        exact
    }

    fn bump_version(&mut self) -> bool {
        if let Some(version) = self.version.checked_add(1) {
            self.version = version;
            true
        } else {
            self.mix.retain(&[]);
            self.members.clear();
            self.receive_epochs.clear();
            false
        }
    }

    fn cut_receive_epoch(&mut self) {
        // Global discontinuities are deliberately stricter than a single
        // member edit. No pre-boundary batch is relabeled, even when its
        // SSRC and all roster fields are identical after recovery.
        if self.bump_version() {
            for epoch in self.receive_epochs.values_mut() {
                *epoch = ReceiveEpoch { identity_since: self.version, policy_since: self.version };
            }
        }
    }

    fn set_deaf(&mut self, deaf: bool) {
        let was_silent = self.mix.silenced();
        self.mix.set_deaf(deaf);
        if self.mix.silenced() != was_silent { self.cut_receive_epoch(); }
    }

    fn set_master(&mut self, gain: f32) {
        let was_silent = self.mix.silenced();
        self.mix.set_master(gain);
        if self.mix.silenced() != was_silent { self.cut_receive_epoch(); }
    }

    // Called while holding the confirmed output gate, in the same lock order
    // as speaker_pull. A healthy handoff never crosses a no-output edge,
    // but a successful replacement is still a new PCM presentation epoch.
    fn activate_output(&mut self) {
        self.mix.clear_received_audio();
        self.output_ready = true;
        self.cut_receive_epoch();
    }

    fn set_output_ready(&mut self, ready: bool) {
        if self.output_ready != ready {
            self.mix.clear_received_audio();
            self.output_ready = ready;
            self.cut_receive_epoch();
        }
    }

    // One bounded transport step may return Lost, Back and Audio together.
    // No Audio in such a batch is provably post-recovery. Retire known
    // sequence numbers only under each exact continuous identity; never
    // relabel a reused SSRC from a stale version. All future steps must use
    // the new global receive boundary.
    fn discard_boundary_batch(&mut self, version: u64, events: &[LinkEvent]) {
        self.mix.clear_received_audio();
        for event in events {
            if let LinkEvent::Audio { ssrc, seq, payload } = event
                && self.identity_epoch(version, *ssrc).is_some() {
                self.mix.discard_received_packet(*ssrc, *seq, payload);
            }
        }
        self.cut_receive_epoch();
    }

    fn identity_epoch(&self, version: u64, ssrc: u32) -> Option<ReceiveEpoch> {
        let epoch = *self.receive_epochs.get(&ssrc)?;
        (version >= epoch.identity_since && version <= self.version
            && self.members.iter().any(|m| m.ssrc == ssrc)).then_some(epoch)
    }

    fn admits(&self, version: u64, ssrc: u32) -> bool {
        self.identity_epoch(version, ssrc).is_some_and(|epoch| version >= epoch.policy_since)
            && self.members.iter().any(|m| m.ssrc == ssrc && !m.muted && m.gain > 0.0)
    }

    fn receive(&mut self, version: u64, ssrc: u32, seq: u64, payload: &[u8]) -> bool {
        // A step predating *this* incarnation or a global boundary must
        // not even move the replacement stream's floor. Unchanged peers
        // are still proven by their continuous interval, not a new policy
        // imputed to a previous transport roster.
        let Some(epoch) = self.identity_epoch(version, ssrc) else { return false; };
        if version < epoch.policy_since {
            // This exact continuous stream crossed a personal cut while the
            // step was in flight (including mute->unmute ABA). Retire the
            // old packet instead of admitting it under the new controls.
            self.mix.retire_delayed_packet(ssrc, seq, payload);
            return false;
        }
        if !self.output_ready {
            // A device can be unavailable while the transport stays online.
            // Account for current-stream arrivals without accumulating audio
            // for an eventual speaker, even if no callback is running.
            self.mix.discard_received_packet(ssrc, seq, payload);
            return false;
        }
        let audible = self.admits(version, ssrc);
        self.mix.push(ssrc, seq, payload);
        audible
    }

    fn talking_snapshot(&self,mut ids:Vec<u32>,me:bool,generation:TalkingGeneration)->EngineEvent{
        if self.scope.is_none(){
            if me{ids.insert(0,ME);}
            return EngineEvent::Talking(ids);
        }
        let roster:Vec<_>=self.members.iter().map(|m|(m.who,m.revision,m.ssrc)).collect();
        let active=roster.iter().copied().filter(|m|ids.contains(&m.2)).collect();
        EngineEvent::TalkingScoped{generation,roster,active,me}
    }

    fn talking_event_at(&self, me: bool, generation: TalkingGeneration, now: Instant) -> EngineEvent {
        // Caller holds the one receive lock: the decayed mixer activity and
        // member identities cannot straddle a roster replacement or SSRC reuse.
        self.talking_snapshot(self.mix.talking_at(now), me, generation)
    }
}

struct Shared {
    gate: Mutex<Gate>,
    receive: Mutex<ReceivePolicy>,
    output: Mutex<OutputGate>,
    retired: AtomicBool,
    // The final bounded transport step and scope-local key changes are fenced
    // here; backend open/drop and worker join never run under this lock.
    life: Mutex<InputLifetime>,
}

// There is one physical PTT adapter. Delayed cleanup by a superseded
// engine must not clear a key edge accepted by its replacement.
static PTT_ENGINE: Mutex<Option<std::sync::Weak<Shared>>> = Mutex::new(None);

impl Shared {
    fn claim_keys(this: &Arc<Self>) {
        let mut owner = PTT_ENGINE.lock().unwrap_or_else(|p| p.into_inner());
        *owner = Some(Arc::downgrade(this));
        ptt::reset();
    }

    fn reset_owned_keys(&self, release: bool) {
        let mut owner = PTT_ENGINE.lock().unwrap_or_else(|p| p.into_inner());
        if owner.as_ref().is_some_and(|w| std::ptr::eq(w.as_ptr(), self)) {
            ptt::reset();
            if release { *owner = None; }
        }
    }

    fn reset_key(&self) {
        let _life = self.life.lock().unwrap_or_else(|p| p.into_inner());
        if !self.retired.load(Ordering::Acquire) { self.reset_owned_keys(false); }
    }

    // The sampler and the reducer handoff both read one coherent gate/key/
    // receive state. Keep the worker's gate -> lifetime -> key lock order.
    fn with_talking_generation<R>(
        &self,
        observe: impl FnOnce(TalkingGeneration, &ReceivePolicy, Option<Permit>) -> R,
    ) -> Option<R> {
        let gate = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        let _life = self.life.lock().unwrap_or_else(|p| p.into_inner());
        if gate.stop || !gate.connected || self.retired.load(Ordering::Acquire) {
            return None;
        }
        ptt::with_key(gate.key.as_deref(), |key| {
            let permit = gate.permit(key);
            let capture_live = permit.is_some_and(|permit| {
                gate.live_capture.as_ref().is_some_and(|live| {
                    let proof = &live.proof;
                    proof.permit() == permit
                        && gate.capture_context == Some(proof.context)
                        && gate.input_route.as_ref() == Some(&proof.route)
                        && live.confirms(proof)
                })
            });
            let rx = self.receive.lock().unwrap_or_else(|p| p.into_inner());
            Some(observe(TalkingGeneration {
                capture_generation: gate.generation,
                key_epoch: key.epoch,
                receive_revision: rx.version,
                capture_live,
            }, &rx, permit))
        })
    }

    // Preserve the speaker callback's output -> receive lock order. A cut
    // synchronously invalidates PCM already returned by the old Pull, not
    // just the mixer queue. No backend calls that can open, block or join.
    fn revise_receive<R>(&self, edit: impl FnOnce(&mut ReceivePolicy) -> R) -> R {
        self.revise_member_output(|_, rx| edit(rx))
    }

    fn revise_member_output<R>(&self, edit: impl FnOnce(&OutputGate, &mut ReceivePolicy) -> R) -> R {
        let output = self.output.lock().unwrap_or_else(|p| p.into_inner());
        let mut rx = self.receive.lock().unwrap_or_else(|p| p.into_inner());
        let before = rx.version;
        let result = edit(&output, &mut rx);
        if rx.version != before || before == u64::MAX {
            if let Some(active) = &output.active { active.retirement.discard_pcm(); if let Some(s)=&active.presented {s.discard();} }
        }
        result
    }

    fn retire(&self) {
        let mut input = self.life.lock().unwrap_or_else(|p| p.into_inner());
        if self.retired.swap(true, Ordering::AcqRel) { return; }
        // Cancel graph/open work and seal even a prepared-but-not-yet-armed
        // stream, without waiting for the decoder, native supervisor, or Drop.
        input.retire();
        self.reset_owned_keys(true);
        stop_output(self);
        let mut rx = self.receive.lock().unwrap_or_else(|p| p.into_inner());
        rx.set_output_ready(false);
        rx.replace(Vec::new());
        rx.mix.retain(&[]);
    }
}

/// The transport seam is also the no-network fake used by regression tests.
/// discard_pending is a hard V5 contract: clear encoded RTP and retransmit
/// buffers, preserving receive/ICE/DTLS; failure must close rather than leak.
trait Transport: Send {
    fn ssrc(&self) -> u32;
    fn send_audio(&mut self, seq: u64, time: u32, payload: &[u8]);
    fn expect_speakers(&mut self, list: &[u32]);
    fn step(&mut self, max_wait: Duration, events: &mut Vec<LinkEvent>) -> Result<(), String>;
    fn discard_pending(&mut self) -> Result<(), String>;
    fn close(&mut self);
    fn how_far(&self) -> String;
    #[cfg(test)]
    fn after_step(&mut self) {}
}
impl Transport for Link {
    fn ssrc(&self) -> u32 { Link::ssrc(self) }
    fn send_audio(&mut self, seq: u64, time: u32, payload: &[u8]) { Link::send_audio(self, seq, time, payload); }
    fn expect_speakers(&mut self, list: &[u32]) { Link::expect_speakers(self, list); }
    fn step(&mut self, max_wait: Duration, events: &mut Vec<LinkEvent>) -> Result<(), String> { Link::step(self,max_wait,events) }
    fn discard_pending(&mut self) -> Result<(), String> {
        // B3 must merge V5's real owner-local send queue purge, not a no-op or
        // receive-only clear. Err must terminate this old encrypted transport.
        Link::discard_audio(self)
    }
    fn close(&mut self) { Link::close(self); }
    fn how_far(&self) -> String { Link::how_far(self) }
}

pub struct Engine {
    shared: Arc<Shared>,
    control: ControlSender<Control>,
    transitions: Mutex<()>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(link: Link, config: EngineConfig, on_event: OnEvent) -> Self {
        Self::start_with(link, config, Box::new(System), on_event)
    }
    pub fn start_with(link: Link, config: EngineConfig, backend: Box<dyn Backend>, on_event: OnEvent) -> Self {
        Self::start_transport(Box::new(link), config, backend, on_event)
    }
    /// Production path: bind receive authority before any worker can accept an SSRC.
    pub fn start_scoped(link: Link, config: EngineConfig, call: ptt::PadCall, on_event: OnEvent) -> Self {
        Self::start_bound(Box::new(link), config, Box::new(System), Some(call), on_event, None)
    }
    /// Subscribe before the first asynchronous default/preferred output can activate.
    pub fn start_scoped_with_output(link: Link, config: EngineConfig, call: ptt::PadCall,
        on_event: OnEvent, changed: OnOutputChanged) -> Self {
        Self::start_bound(Box::new(link), config, Box::new(System), Some(call), on_event, Some(changed))
    }
    fn start_transport(transport: Box<dyn Transport>, config: EngineConfig, backend: Box<dyn Backend>, on_event: OnEvent) -> Self {
        Self::start_bound(transport, config, backend, None, on_event, None)
    }
    fn start_bound(transport: Box<dyn Transport>, config: EngineConfig, backend: Box<dyn Backend>, scope: Option<ptt::PadCall>, on_event: OnEvent, changed: Option<OnOutputChanged>) -> Self {
        let mut mixer = Mixer::new(config.output_gain);
        mixer.set_deaf(config.deaf);
        let mut initial_gate=Gate::new(&config);
        initial_gate.duplex_call=scope;
        let shared = Arc::new(Shared { gate: Mutex::new(initial_gate), receive: Mutex::new(ReceivePolicy { scope, version: 0, receive_epochs: HashMap::new(), members: Vec::new(), output_ready: false, mix: mixer }), output: Mutex::new(OutputGate::default()), retired: AtomicBool::new(false), life: Mutex::default() });
        Shared::claim_keys(&shared);
        let (control, controls) = mpsc::channel();
        let state = Arc::clone(&shared);
        let thread = std::thread::Builder::new().name("voice".into())
            .spawn(move || run(transport, config, backend, state, controls, on_event, changed))
            .expect("starting voice worker");
        Self { shared, control, transitions: Mutex::new(()), thread: Some(thread) }
    }

    // Must hold transitions for policy/queue ordering. Closing methods wait
    // for old committed capture/PCM/codec destruction and V5 purge or close.
    // An uncommitted open is cancelled and kept sealed while its backend reaps;
    // a dead worker disconnects the acknowledgement.
    fn barrier(&self) {
        if self.shared.retired.load(Ordering::Acquire) { return; }
        let (ack, receiver) = mpsc::channel();
        if self.control.send(Control::Barrier(ack)).is_ok() { let _ = receiver.recv(); }
    }

    /// Only after V1/V3 validated a fresh explicit user grant for THIS engine's
    /// current account, call target and generation. Never call from prefs,
    /// device enumeration, an unscoped unmute, or a transport callback.
    pub fn grant_microphone(&self) {self.grant_for(None, None, None);}
    /// Called by the same actor ONLY after checking its real capture ticket,
    /// exact call and consent. Generic grants do not admit physical-pad input.
    pub fn grant_microphone_scoped(&self,call:ptt::PadCall) {
        if !call.valid(){self.revoke_microphone();return;}
        self.grant_for(Some(call), None, None);
    }

    /// The client captures this immutable context at renewed explicit consent.
    /// The worker still requires the current joined scope and live PTT permit.
    pub fn grant_microphone_with_proof(&self, context: InputCaptureContext) {
        if !context.call.valid() || context.setup == 0 { self.revoke_microphone(); return; }
        self.grant_for(Some(context.call), Some(context), None);
    }

    /// The client supplies the exact currently committed preference at fresh
    /// explicit consent. Resolve/pin is still required; a worker selection
    /// that the client never accepted may not grant capture for another device.
    pub fn grant_microphone_with_preference(&self, context: InputCaptureContext,
        expected: Option<&str>) -> bool {
        if !context.call.valid() || context.setup == 0 {
            self.revoke_microphone();
            return false;
        }
        self.grant_for(Some(context.call), Some(context), Some(expected))
    }


    /// Recheck a queued open against the current engine and key generation.
    /// Even before the worker publishes Closed, a release/revocation is false.
    pub fn input_capture_is_current(&self, proof: &InputCaptureProof) -> bool {
        self.with_current_input_capture(proof, || ()).is_some()
    }

    /// Linearize a small, pure actor state update against the exact permit.
    /// The closure must not perform I/O, take external locks or call Engine.
    pub fn with_current_input_capture<R>(&self, proof: &InputCaptureProof, accept: impl FnOnce() -> R) -> Option<R> {
        self.with_duplex_gate(proof, |_| accept())
    }

    fn with_duplex_gate<R>(&self, proof: &InputCaptureProof, accept: impl FnOnce(&Gate) -> R) -> Option<R> {
        let gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
        if self.shared.retired.load(Ordering::Acquire) || gate.capture_context != Some(proof.context)
            || gate.input_route.as_ref() != Some(&proof.route)
            || !gate.live_capture.as_ref().is_some_and(|live| live.confirms(proof)) { return None; }
        ptt::with_key(gate.key.as_deref(), |key|
            (gate.permit(key) == Some(proof.permit())).then(||accept(&gate)))
    }

    /// Apply only a pure in-memory activity update. No I/O, external locks
    /// or Engine reentry in the closure. The generation check and acceptance
    /// are held against route/permission/roster transitions as one operation.
    pub fn with_current_talking<R>(
        &self,
        scope: ptt::PadCall,
        sampled: TalkingGeneration,
        accept: impl FnOnce(TalkingGeneration) -> R,
    ) -> Option<R> {
        self.shared.with_talking_generation(|current, rx, _| {
            (scope.valid() && rx.scope == Some(scope) && current == sampled).then(|| accept(current))
        }).flatten()
    }

    fn grant_for(&self,scope:Option<ptt::PadCall>, context: Option<InputCaptureContext>, expected: Option<Option<&str>>) -> bool {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
        if gate.stop || self.shared.retired.load(Ordering::Acquire) { return false; }
        if let Some(expected)=expected {
            if !gate.connected || gate.input_pending || gate.input.as_deref()!=expected
                || gate.duplex_call.is_some_and(|call|scope!=Some(call))
                || context.is_some_and(|current|gate.lost_capture_context.is_some_and(|old|
                    old.call==current.call && old.setup==current.setup
                        && current.capture_revision<=old.capture_revision))
                || gate.input_route.as_ref().is_some_and(|pin|
                    !input_route_matches(expected,Some(pin))) {
                gate.revoke();
                self.shared.reset_key();
                return false;
            }
        }
        if !gate.consent || gate.pad_scope!=scope || gate.capture_context != context {
            gate.pad_scope=scope;
            gate.capture_context = context;
            if context.is_some() { gate.last_capture_context=context; }
            // Rejoin/renewed consent must verify the saved pin again. This
            // does not silently select a different default or replacement.
            gate.input_checked = false;
            gate.consent = true;
            gate.cut();
            gate.consent_generation = gate.generation;
            self.shared.reset_key();
        }
        true
    }

    /// Stop media authority now, including committed input and queued audio.
    /// A still-opening, sealed native candidate is cancelled and reaped separately.
    /// A new explicit grant, join, and unmute are needed before reopening.
    pub fn revoke_microphone(&self) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            gate.revoke();
            self.shared.reset_key();
        }
        self.barrier();
    }

    /// Join permission is NOT microphone consent.
    pub fn set_transmit(&self, on: bool) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if on && !gate.stop {
                if !gate.joined { gate.joined = true; gate.cut(); self.shared.reset_key(); }
            } else if !on {
                gate.revoke();
                self.shared.reset_key();
            }
        }
        if !on { self.barrier(); }
    }

    /// Unmute cannot create consent. A mute closes capture + all queued media,
    /// but the explicit grant can remain valid inside this same joined call.
    pub fn set_muted(&self, muted: bool) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if gate.muted != muted || muted {
                gate.muted = muted; gate.cut(); self.shared.reset_key();
            }
        }
        if muted { self.barrier(); }
    }
    /// Synchronous authority cut; device destruction/worker join may finish later.
    pub fn retire_call(&self) { self.shared.retire(); }

    pub fn set_deaf(&self, deaf: bool) { self.shared.revise_receive(|rx| rx.set_deaf(deaf)); }
    pub fn set_output_gain(&self, gain: f32) { self.shared.revise_receive(|rx| rx.set_master(finite_gain(gain))); }
    pub fn set_input_gain(&self, gain: f32) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        let gain = finite_gain(gain);
        if self.control.send(Control::InputGain(gain)).is_ok() && gain == 0.0 {
            // Do not return from a hard zero with audible PCM staged in transport.
            self.barrier();
        }
    }

    /// Install the two independent preferences only for a live, permit-checked
    /// capture. This does not open input, select a device or attest processing.
    pub fn set_duplex_processing(&self, proof: &InputCaptureProof, selected: DuplexConfig) -> bool {
        if selected.noise_suppression {
            DuplexFilters::prepare();
        }
        self.with_duplex_gate(proof, |gate| {
            gate.duplex_call == Some(proof.context.call)
                && gate.duplex.borrow_mut().configure(selected)
        })
        .unwrap_or(false)
    }

    /// Select only for the observed capture AND speaker activation. Recovery
    /// may reuse the same public request and device route; neither identifies
    /// a new pipe. None is a stale scope, Some(false) is a current failure.
    pub fn set_duplex_processing_scoped(&self, proof: &InputCaptureProof,
        expected_output: Option<u64>, selected: DuplexConfig) -> Option<bool> {
        if selected.noise_suppression {
            DuplexFilters::prepare();
        }
        self.with_duplex_gate(proof, |gate| {
            if gate.duplex_call != Some(proof.context.call) { return None; }
            // Existing gate/key -> output order. Keep the exact activation
            // locked through the in-memory selection, not merely a precheck
            // followed by a mutator that might target the replacement.
            let output = self.shared.output.lock().unwrap_or_else(|p| p.into_inner());
            if self.shared.retired.load(Ordering::Acquire) || output.stopped || !output.media_online
                || output.live_activation().map(|active| active.generation) != expected_output
            { return None; }
            Some(gate.duplex.borrow_mut().configure(selected))
        }).flatten()
    }

    /// Read only fresh observations; an unconfirmed or replaced output, stale
    /// frame, PTT edge, capture cut or retired engine cannot report applied AEC.
    pub fn duplex_readback(&self, proof: &InputCaptureProof) -> Option<DuplexReadback> {
        self.duplex_readback_clock(proof, PcmTime::now)
    }
    fn duplex_readback_clock(
        &self,
        proof: &InputCaptureProof,
        clock: impl FnOnce() -> PcmTime,
    ) -> Option<DuplexReadback> {
        self.with_duplex_gate(proof, |gate| {
            if gate.duplex_call != Some(proof.context.call) {
                return None;
            }
            let d = gate.duplex.borrow();
            let now = clock();
            let fresh = d
                .last_capture
                .is_some_and(|(p, t)| p == proof.permit() && timely(now, t, RECEIPT_AGE));
            let echo_applied = fresh
                && d.echo_applied
                && d.reference.is_some_and(|(origin, sequence, t)| {
                    timely(now, t, RECEIPT_AGE)
                        && with_presented_source(&self.shared, proof, d.selection, |s, source| {
                            s == origin && source.receipt_current(s,sequence)
                        }) == Some(true)
                });
            Some(DuplexReadback {
                selected: d.config,
                echo_applied,
                noise_applied: fresh && d.noise_applied,
            })
        })
        .flatten()
    }

    /// Internal integration seam for a future sink **presentation** monitor.
    /// Never install an RTP decoder, mixer Pull, pipe writer or UI callback.
    /// The activation belongs to exactly one validated output and one engine.
    pub(crate) fn bind_presented_source(
        &self,
        generation: u64,
        route: &DeviceRoute,
        source: Arc<dyn PresentedReference>,
    ) -> bool {
        let Ok(mut out) = self.shared.output.try_lock() else {
            return false;
        };
        if self.shared.retired.load(Ordering::Acquire) || out.stopped || !out.media_online {
            return false;
        }
        let Some(active) = out
            .active
            .as_mut()
            .filter(|a| a.generation == generation && a.route == *route && a.retirement.is_live())
        else {
            return false;
        };
        active.bind_presentation(source)
    }

    /// Establish an origin on the backend control thread *before* collecting
    /// a sink window. Never block an RT callback on this control call or
    /// retroactively label old PCM. A missing/contended route grants nothing.
    pub(crate) fn presented_scope_at_render(
        &self,
        proof: &InputCaptureProof,
        generation: u64,
    ) -> Option<PresentedScope> {
        self.with_duplex_gate(proof, |g| {
            let mut dsp = g.duplex.borrow_mut();
            if !dsp.config.echo_cancellation {
                return None;
            }
            with_presented_source(&self.shared, proof, dsp.selection, |s, source| {
                if s.output_generation != generation {
                    return None;
                }
                dsp.observer = Some(Arc::downgrade(source));
                Some(s)
            })
            .flatten()
        })
        .flatten()
    }

    /// Configure the outgoing PCM path only. Does not open or authorize input,
    /// change manual volume, or perturb the receive/output policy or RTP clock.
    pub fn set_input_processing(&self, config: InputProcessingConfig) {
        let _ = self.control.send(Control::InputProcessing(config, None));
    }

    /// Queuing is not application. The callback must only enqueue a wake;
    /// the actor can read the worker's proof without waiting on either thread.
    pub fn set_input_processing_tracked(&self, config: InputProcessingConfig,
        reply: impl FnOnce(InputProcessingReadback) + Send + 'static,
    ) -> bool {
        !self.shared.retired.load(Ordering::Acquire)
            && self.control.send(Control::InputProcessing(config, Some(Box::new(reply)))).is_ok()
    }

    /// Stage one exact field under the speaker-pull fence. The actor keeps
    /// the preference unchanged until the original worker reads the installed
    /// mixer controls and the actor rechecks that proof at its own turn.
    pub fn change_member_tracked(&self, call: ptt::PadCall, before: ReceiveMember, after: ReceiveMember,
        reply: impl FnOnce(bool) + Send + 'static) -> Option<MemberMixReadback> {
        if !before.same_stream(&after) || !after.gain.is_finite() || !(0.0..=4.0).contains(&after.gain)
            || (before.gain != after.gain && before.muted != after.muted) { return None; }
        let proof = self.shared.revise_member_output(|out, rx| {
            let output = member_output(&self.shared, out, rx, call)?;
            if !rx.has_member_controls(before) { return None; }
            let mut members = rx.members.clone();
            *members.iter_mut().find(|m| m.same_stream(&before))? = after;
            if !rx.replace(members) || !rx.has_member_controls(after) { return None; }
            let lease = rx.mix.bind_member_controls(after.ssrc);
            Some(MemberMixReadback { owner: Arc::downgrade(&self.shared), call, output, lease, before, after })
        })?;
        if self.control.send(Control::VerifyMember(proof.clone(), Box::new(reply))).is_err() {
            proof.withdraw();
            return None;
        }
        Some(proof)
    }

    /// True only for a fully installed membership policy, not an audible-output
    /// receipt. Overflow, ambiguous identity or normalized gain cannot attest
    /// the original request (even when its surviving subset is unchanged).
    pub fn set_receive_members(&self, call: ptt::PadCall, members: Vec<ReceiveMember>) -> bool {
        self.shared.revise_receive(|rx| {
            if self.shared.retired.load(Ordering::Acquire) || !call.valid() || rx.scope != Some(call) { return false; }
            rx.replace(members)
        })
    }
    // Compatibility for unscoped engines. Bare SSRCs can never change an
    // authenticated actor's receive snapshot.
    pub fn set_speakers(&self, list: Vec<u32>) {
        self.shared.revise_receive(|rx| {
            if rx.scope.is_some() || self.shared.retired.load(Ordering::Acquire) { return; }
            let mut ids = list; ids.sort_unstable(); ids.dedup();
            let members = ids.into_iter().filter(|id| *id != 0).map(|ssrc|
                rx.members.iter().find(|m| m.ssrc == ssrc).copied().unwrap_or(ReceiveMember {
                    who: u64::from(ssrc), revision: 1, ssrc, gain: 1.0, muted: false,
                })).collect();
            rx.replace(members);
        });
    }
    fn edit_legacy_member(&self, ssrc: u32, edit: impl FnOnce(&mut ReceiveMember)) {
        self.shared.revise_receive(|rx| {
            if rx.scope.is_some() || self.shared.retired.load(Ordering::Acquire) { return; }
            let mut next = rx.members.clone();
            if let Some(m) = next.iter_mut().find(|m| m.ssrc == ssrc) { edit(m); rx.replace(next); }
        });
    }
    pub fn set_person_gain(&self, ssrc: u32, gain: f32) { self.edit_legacy_member(ssrc, |m| m.gain = gain); }
    pub fn set_person_muted(&self, ssrc: u32, muted: bool) { self.edit_legacy_member(ssrc, |m| m.muted = muted); }
    pub fn set_push_to_talk(&self, key: Option<String>) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if gate.key == key { return; }
            gate.key = key; gate.cut(); self.shared.reset_key();
        }
        self.barrier();
    }
    pub fn set_input_device(&self, device: Option<String>) { self.select_input(None, device); }

    /// Retire capture and egress before resolving any new device. The tagged
    /// receipt proves a current selection, never microphone authorization.
    pub fn set_input_device_scoped(&self, request: u64, device: Option<String>) { self.select_input(Some(request), device); }

    fn select_input(&self, request: Option<u64>, device: Option<String>) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        let selection = {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if gate.stop || self.shared.retired.load(Ordering::Acquire) { return; }
            gate.revoke();
            self.shared.reset_key();
            let Some(selection) = gate.input_selection.checked_add(1) else { return; };
            gate.input_selection = selection;
            // A scoped choice arriving after Lost but before the actor sees
            // that edge is also unadmitted. Deliver its tagged failure from
            // the worker; a later Back cannot revive this selection.
            gate.input_pending = gate.connected || request.is_none();
            selection
        };
        self.barrier(); // purge old committed media before resolution
        // A tagged result is delivered by the worker; the actor, including
        // mute and leave transactions, need not wait for the native graph.
        let _ = self.control.send(Control::Input { selection, request, device });
    }

    /// Small pure state updates only: no engine reentry, I/O or external locks.
    /// Pending proposals do not own the mixer. Loss/stop/replacement revoke this
    /// exact activation before its retirement handle can be reused.
    pub fn with_active_output<R>(&self, accept: impl FnOnce(Option<u64>, &DeviceRoute) -> R) -> Option<R> {
        self.with_active_output_generation(|_, request, route| accept(request, route))
    }

    /// The exact activation's generation is internal to this engine/call,
    /// distinct from the public settings request and native device identity.
    /// A same-endpoint recovery advances it even if both others are unchanged.
    pub fn with_active_output_generation<R>(&self, accept: impl FnOnce(u64, Option<u64>, &DeviceRoute) -> R) -> Option<R> {
        let output = self.shared.output.lock().unwrap_or_else(|p| p.into_inner());
        if self.shared.retired.load(Ordering::Acquire) { return None; }
        output.live_activation()
            .map(|active| accept(active.generation, active.request, &active.route))
    }

    pub fn set_output_device(&self, device: Option<String>) { self.select_output(None, device); }
    pub fn set_output_device_scoped(&self, request: u64, device: Option<String>) { self.select_output(Some(request), device); }

    fn select_output(&self, request: Option<u64>, device: Option<String>) {
        let mut output = self.shared.output.lock().unwrap_or_else(|p| p.into_inner());
        let Some(generation) = output.select() else { return; };
        let _ = self.control.send(Control::Output(OutputRequest { generation, request, device, recovery: false }));
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.retire_call();
        // Synchronous destruction, not a detached task with an open microphone.
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}

fn finite_gain(gain: f32) -> f32 { if gain.is_finite() { gain.clamp(0.0, 4.0) } else { 0.0 } }

type InputStream = Mutex<Box<dyn Stream>>;

struct LiveCapture {
    proof: InputCaptureProof,
    // Do not prolong capture (or form a cycle through its callback).
    stream: std::sync::Weak<InputStream>,
}

impl LiveCapture {
    fn confirms(&self, requested: &InputCaptureProof) -> bool {
        self.proof == *requested && self.stream.upgrade().is_some_and(|stream| {
            // These are the backend's local stream observations, not a new
            // device enumeration/open. Reject observed loss before the
            // queued worker fault or actor close message has arrived.
            let stream = stream.lock().unwrap_or_else(|p| p.into_inner());
            stream.failure().is_none() && stream.route().as_ref() == Some(&requested.route)
        })
    }
}

struct CapturedFrame {
    captured_at: PcmTime,
    pcm: [f32; FRAME],
}

fn next_fresh_capture(frames: &Receiver<CapturedFrame>, now: PcmTime) -> Option<CapturedFrame> {
    // The caller still holds the admission gate; never drain beyond capacity
    // or catch up by transmitting multiple frames in one transport poll.
    for _ in 0..QUEUE_FRAMES {
        let frame = frames.try_recv().ok()?;
        if !now.exceeds(frame.captured_at, CAPTURE_QUEUE_MAX_AGE) {
            return Some(frame);
        }
    }
    None
}

#[derive(Default)]
struct InputLifetime {
    // At most one native input job and one prepared/committed stream per engine.
    opening: Option<std::sync::Weak<AtomicBool>>,
    stream: Option<std::sync::Weak<InputRetirement>>,
}

impl InputLifetime {
    fn retire(&mut self) {
        if let Some(cancelled) = self.opening.take().and_then(|weak| weak.upgrade()) {
            cancelled.store(true, Ordering::Release);
        }
        if let Some(stream) = self.stream.take().and_then(|weak| weak.upgrade()) { stream.retire(); }
    }
}

// A stop signal for the exact local stream, not a route or a grant.
// The weak lifetime slot never keeps a released capture or backend alive.
struct InputRetirement {
    armed: Arc<AtomicBool>,
    native: Option<OutputRetirement>,
}

impl InputRetirement {
    fn retire(&self) {
        self.armed.store(false, Ordering::Release);
        if let Some(native) = &self.native { native.retire(); }
    }
}

struct Capture {
    permit: Permit,
    consent_generation: u64,
    // Drop stream first; the callback's only producer disappears before the queue.
    stream: Arc<InputStream>,
    frames: Receiver<CapturedFrame>,
    pinned_route: Option<DeviceRoute>,
    proof: Option<InputCaptureProof>,
    retirement: Arc<InputRetirement>,
}
fn open_mic(backend: &dyn Backend, device: Option<&str>, expected: Option<&DeviceRoute>,
    shared: &Arc<Shared>, permit: Permit, consent_generation: u64,
    cancelled: &AtomicBool) -> Result<Capture, String> {
    let (tx, frames) = mpsc::sync_channel(QUEUE_FRAMES);
    let armed = Arc::new(AtomicBool::new(false));
    let admit = armed.clone();
    let callback_owner = Arc::clone(shared);
    let stream = backend.open_input_candidate(device, expected, Box::new(move |pcm| {
        // Startup PCM never becomes a future frame, even if the eventual
        // route/permission is accepted. Only the media worker arms the latch.
        if !admit.load(Ordering::Acquire) { return; }
        // The real-time callback never waits on the network/UI or accepts old
        // generation data. Wrong frame lengths / non-finite samples are dropped.
        let Ok(gate) = callback_owner.gate.try_lock() else { return; };
        if callback_owner.retired.load(Ordering::Acquire) || gate.current() != Some(permit) || pcm.len() != FRAME { return; }
        let captured_at = PcmTime::now();
        let mut frame = [0f32; FRAME];
        for (dst, v) in frame.iter_mut().zip(pcm) {
            *dst = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
        }
        let _ = tx.try_send(CapturedFrame { captured_at, pcm: frame });
    }), cancelled)?;
    // A successful open or matching preference name is not a route receipt.
    // Check all three service identities on the actual running stream before
    // any captured frame can enter egress.
    let live = stream.route();
    if let Some(expected) = expected {
        if expected.id.is_empty() || live.as_ref() != Some(expected) {
            return Err("The selected microphone route was not verified after opening".into());
        }
    }
    if let Some(error) = stream.failure() { return Err(error); }
    let retirement = Arc::new(InputRetirement { armed, native: stream.local_input_retirement() });
    {
        let mut life = shared.life.lock().unwrap_or_else(|p| p.into_inner());
        if shared.retired.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire) {
            retirement.retire();
            return Err("microphone selection or permission superseded".into());
        }
        // The actor may Leave after native open succeeds but before the media
        // worker receives its result. Registration does not arm the callback.
        life.stream = Some(Arc::downgrade(&retirement));
    }
    Ok(Capture { permit, consent_generation, stream: Arc::new(Mutex::new(stream)),
        frames, pinned_route: expected.cloned(), proof: None, retirement })
}

fn capture_fault(gate: &Gate, c: &Capture) -> Option<String> {
    if !gate.consent || gate.consent_generation != c.consent_generation { return None; }
    let stream = c.stream.lock().unwrap_or_else(|p| p.into_inner());
    stream.failure().or_else(||
        c.pinned_route.as_ref().filter(|p| stream.route().as_ref() != Some(*p))
            .map(|_| "The live microphone route changed; select and authorize it again".to_owned()))
}
// One input slot owns both non-capturing graph reads and capture opens.
// The worker never waits for a backend while holding its gate, and an old
// job's result cannot own a later selection, call, consent or PTT edge.
#[derive(Clone)]
struct InputLease {
    selection: u64,
    consent: u64,
    context: Option<InputCaptureContext>,
    device: Option<String>,
    pin: Option<DeviceRoute>,
}

fn input_route_matches(expected:Option<&str>, route:Option<&DeviceRoute>)->bool {
    route.is_some_and(|route| !route.id.is_empty() && route.serial!=0 && route.instance!=0
        && expected.is_none_or(|id|id==route.id.as_str()))
}

impl InputLease {
    fn from_gate(gate: &Gate) -> Self {
        Self { selection: gate.input_selection, consent: gate.consent_generation,
            context: gate.capture_context, device: gate.input.clone(), pin: gate.input_route.clone() }
    }
    fn current(&self, gate: &Gate) -> bool {
        !gate.input_pending && gate.consent && gate.joined && gate.connected
            && self.selection == gate.input_selection && self.consent == gate.consent_generation
            && self.context == gate.capture_context && self.device == gate.input
            && self.pin == gate.input_route
    }
}

#[derive(Clone)]
enum InputJob {
    Select { selection: u64, request: Option<u64>, device: Option<String> },
    Resolve(InputLease),
    Open(InputLease, Permit),
}

impl InputJob {
    fn current(&self, gate: &Gate) -> bool {
        !gate.stop && match self {
            Self::Select { selection, .. } => gate.input_pending && *selection == gate.input_selection,
            Self::Resolve(lease) => lease.current(gate) && !gate.input_checked,
            Self::Open(lease, permit) => lease.current(gate) && gate.input_checked
                && gate.current() == Some(*permit),
        }
    }
    fn report_superseded(self, on_event: &OnEvent) {
        if let Self::Select { request: Some(request), device, .. } = self {
            on_event(EngineEvent::InputDeviceApplied { request, selection: device,
                result: Err("microphone selection superseded".into()) });
        }
    }
}

enum PreparedInput {
    Route(Option<DeviceRoute>),
    Capture(Capture),
}

struct OpeningInput {
    job: InputJob,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<PreparedInput, String>>,
    worker: Option<JoinHandle<()>>,
}

impl OpeningInput {
    fn begin(job: InputJob, backend: Arc<dyn Backend>, shared: Arc<Shared>) -> Result<Self, String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut life = shared.life.lock().unwrap_or_else(|p| p.into_inner());
            if shared.retired.load(Ordering::Acquire) {
                return Err("microphone selection or permission superseded".into());
            }
            life.opening = Some(Arc::downgrade(&cancelled));
        }
        let cancel = cancelled.clone();
        let worker_job = job.clone();
        let (tx, result) = mpsc::channel();
        let worker = std::thread::Builder::new().name("voice-input-selection".into()).spawn(move || {
            let prepared = (|| {
                {
                    let gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
                    if shared.retired.load(Ordering::Acquire) || !worker_job.current(&gate) {
                        return Err("microphone selection or permission superseded".into());
                    }
                }
                input_cancelled(&cancel)?;
                let prepared = match worker_job {
                    InputJob::Select { device, .. } => PreparedInput::Route(
                        backend.resolve_input_candidate(device.as_deref(), &cancel)?),
                    InputJob::Resolve(lease) => {
                        let route = backend.resolve_input_candidate(lease.device.as_deref(), &cancel)?;
                        if lease.context.is_some() && !input_route_matches(lease.device.as_deref(),route.as_ref()) {
                            return Err("The selected microphone route was not verified".into());
                        }
                        if lease.pin.as_ref().is_some_and(|pin| route.as_ref() != Some(pin)) {
                            return Err("The microphone route changed; select and authorize it again".into());
                        }
                        PreparedInput::Route(route)
                    }
                    InputJob::Open(lease, permit) => {
                        if lease.context.is_some() && !input_route_matches(lease.device.as_deref(),lease.pin.as_ref()) {
                            return Err("No service-verified microphone route is available".into());
                        }
                        PreparedInput::Capture(open_mic(backend.as_ref(), lease.device.as_deref(),
                            lease.pin.as_ref(), &shared, permit, lease.consent, &cancel)?)
                    }
                };
                input_cancelled(&cancel)?;
                Ok(prepared)
            })();
            // A cancelled native candidate is disposed here, not by an audio
            // callback. An already delivered result is still rechecked by run.
            let _ = tx.send(prepared);
        }).map_err(|e| e.to_string())?;
        Ok(Self { job, cancelled, result, worker: Some(worker) })
    }

    fn finished(&self) -> bool { self.worker.as_ref().is_some_and(|w| w.is_finished()) }

    fn finish(mut self) -> (InputJob, Result<PreparedInput, String>, bool) {
        // Only called after is_finished; never join a pending open in a poll.
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
        let result = self.result.try_recv().unwrap_or_else(|_| Err("microphone selection worker stopped".into()));
        (self.job.clone(), result, self.cancelled.load(Ordering::Acquire))
    }
}

impl Drop for OpeningInput {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            // At engine teardown only: transport and all media authority have
            // already been cut. The real backend observes cancellation.
            let _ = worker.join();
        }
    }
}

/// A single current speaker generation and its exact nonblocking backend
/// write-admission handle. They cannot be published or revoked separately.
struct ActiveOutput {
    // No source until this exact activation binds a real presentation monitor.
    presented: Option<Arc<dyn PresentedReference>>,
    tap_generation: u64,
    generation:u64,
    request:Option<u64>,
    route:DeviceRoute,
    retirement:OutputRetirement,
}

impl ActiveOutput {
    fn bind_presentation(&mut self, source: Arc<dyn PresentedReference>) -> bool {
        // A reader may outlive an engine. Never reuse a tap identity even
        // across simultaneous engines with identical route/request counters.
        static NEXT_TAP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let Ok(next)=NEXT_TAP.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v|v.checked_add(1)) else {
            return false;
        };
        if !self.retirement.is_live() { return false; }
        source.discard(); // no preactivation window or origin may join a new output
        self.tap_generation=next;
        if let Some(old)=self.presented.replace(source) { old.discard(); }
        true
    }
}

/// Control-thread bridge for the optional source of the exact active backend.
/// Never called by Pull, the capture callback, or a network decoder. The
/// existing gate/PTT and output->receive order retain authority.
fn refresh_presented_origin(shared: &Shared) {
    let candidate = {
        let Ok(output)=shared.output.try_lock() else { return; };
        let Some(active)=output.active.as_ref() else { return; };
        let Some(source)=active.retirement.presented_source() else { return; };
        (active.generation,source)
    };
    let (generation,source)=candidate;
    let Ok(gate)=shared.gate.try_lock() else { source.discard(); return; };
    let armed=(|| {
        if shared.retired.load(Ordering::Acquire) { return None; }
        let live=gate.live_capture.as_ref()?;
        let proof=&live.proof;
        if gate.capture_context!=Some(proof.context)
            || gate.input_route.as_ref()!=Some(&proof.route)
            || gate.duplex_call!=Some(proof.context.call)
            || !live.confirms(proof) { return None; }
        ptt::with_key(gate.key.as_deref(), |key| {
            if gate.permit(key)!=Some(proof.permit()) { return None; }
            let mut dsp=gate.duplex.borrow_mut();
            if !dsp.config.echo_cancellation { return None; }
            with_presented_source(shared,proof,dsp.selection,|scope,current| {
                if scope.output_generation!=generation || !Arc::ptr_eq(current,&source)
                    || !source.arm_scope(scope) { return false; }
                dsp.observer=Some(Arc::downgrade(current));
                true
            })
        })
    })()==Some(true);
    if !armed { source.discard(); }
}

/// The latest UI request supersedes pending candidates, not the live output.
#[derive(Default)]
struct OutputGate {
    media_online: bool,
    latest_request: u64,
    pending_selection: Option<u64>,
    // Weak: a failed opener must not keep its callback or a stream alive.
    opening: Option<(u64, std::sync::Weak<SpeakerPreparation>)>,
    active: Option<ActiveOutput>,
    stopped: bool,
}
impl OutputGate {
    fn select(&mut self) -> Option<u64> {
        if self.stopped { return None; }
        if self.media_online {
            // Supersession cuts the candidate, never a still-active route.
            self.cancel_opening();
            self.latest_request = self.latest_request.wrapping_add(1);
            self.pending_selection = Some(self.latest_request);
        }
        // Offline selections carry no lease; Back before dequeue cannot apply them.
        Some(self.latest_request)
    }

    fn cancel_opening(&mut self) {
        if let Some(pending) = self.opening.take().and_then(|(_, weak)| weak.upgrade()) {
            pending.cancel();
        }
    }

    fn live_activation(&self) -> Option<&ActiveOutput> {
        if !self.media_online || self.stopped { return None; }
        // PipeWire can seal the Signal before the worker observes the fault.
        self.active.as_ref().filter(|active| active.retirement.is_live())
    }
    fn active_generation(&self)->Option<u64>{self.active.as_ref().map(|a|a.generation)}
    fn retire_active(&mut self){
        if let Some(old)=self.active.take(){old.retirement.retire(); if let Some(source)=old.presented {source.discard();}}
    }
    fn retire_generation(&mut self,generation:u64)->bool{
        if self.active_generation()!=Some(generation){return false;}
        self.retire_active();
        true
    }
    fn activate(&mut self,generation:u64,request:Option<u64>,route:DeviceRoute,retirement:OutputRetirement)->bool{
        if self.stopped || self.latest_request!=generation || self.active_generation()==Some(generation)
            || !retirement.is_live() {
            return false;
        }
        // The active gate takes the same native handle before the opener is
        // dropped. A subsequent proposal must not retire the confirmed output.
        if self.opening.as_ref().is_some_and(|(owner, _)| *owner == generation)
            && let Some(pending) = self.opening.take().and_then(|(_, weak)| weak.upgrade())
        {
            let _ = pending.release_native();
        }
        // Seal the outgoing pipe before the replacement can consume a frame.
        self.retire_active();
        let source=retirement.presented_source();
        let mut active=ActiveOutput{generation,request,route,retirement,presented:None,tap_generation:0};
        if let Some(source)=source { let _=active.bind_presentation(source); }
        self.active=Some(active);
        true
    }
    fn stop(&mut self){
        self.stopped=true;
        self.cancel_opening();
        self.retire_active();
    }
}

struct OutputRequest {
    generation: u64,
    request: Option<u64>,
    device: Option<String>,
    recovery: bool,
}

impl OutputRequest {
    fn report(self, result: Result<Option<DeviceRoute>, String>, on_event: &OnEvent) {
        // A recovered route retains the original selection identity for
        // readback; it is not a new settings request or its acknowledgement.
        if !self.recovery && let Some(request) = self.request {
            on_event(EngineEvent::OutputDeviceApplied { request, selection: self.device, result });
        }
    }
}

fn stop_output(shared: &Shared) {
    let mut gate = shared.output.lock().unwrap_or_else(|p| p.into_inner());
    // Synchronously seal the exact current backend input to the speaker pipe,
    // including a frame already returned by Pull. No device drop/join here.
    gate.stop();
}

fn speaker_pull(shared: Arc<Shared>, generation: u64) -> Pull {
    // Local to this callback's exact output generation. A contended callback
    // has returned silence without consuming Mixer PCM; the next owned
    // exact-size pull resumes from zero, not the previous full output level.
    let mut gap = false;
    Box::new(move |out| {
        out.fill(0.0);
        if out.len() != FRAME {
            // A zero-length request emitted no samples, so it is not a
            // silence discontinuity. A nonempty wrong shape is silent.
            gap |= !out.is_empty();
            return;
        }
        let Ok(output) = shared.output.try_lock() else { gap = true; return; };
        if shared.retired.load(Ordering::Acquire) || !output.media_online
            || !output.active.as_ref().is_some_and(|active|
                active.generation == generation && active.retirement.is_live()) {
            return;
        }
        // Lock remains held through pull: a stale or silent candidate cannot
        // consume a frame, including during the sole ownership switch.
        let Ok(mut rx) = shared.receive.try_lock() else { gap = true; return; };
        if !rx.output_ready {
            gap = true;
            return;
        }
        if std::mem::take(&mut gap) {
            rx.mix.resume_after_output_gap();
        }
        rx.mix.pull(out);
    })
}

struct Speakers {
    generation:u64,
    stream: Box<dyn Stream>,
    route: DeviceRoute,
    retirement:OutputRetirement,
}

impl Drop for Speakers {
    fn drop(&mut self) {
        // Also seals an invalid or undeliverable candidate before native teardown.
        self.retirement.retire();
    }
}

// Covers both sides of the native open/actor handoff: cancellation is
// observable before a stream exists, and synchronously seals its exact handle
// if the backend has returned one. No device drop or join under either lock.
#[derive(Default)]
struct SpeakerPreparation {
    cancelled: AtomicBool,
    native: Mutex<Option<OutputRetirement>>,
}

impl SpeakerPreparation {
    fn attach(&self, handle: &OutputRetirement) -> bool {
        let mut native = self.native.lock().unwrap_or_else(|p| p.into_inner());
        if self.cancelled.load(Ordering::Acquire) {
            drop(native);
            handle.retire();
            return false;
        }
        *native = Some(handle.clone());
        true
    }

    fn release_native(&self) -> Option<OutputRetirement> {
        self.native.lock().unwrap_or_else(|p| p.into_inner()).take()
    }

    fn retire_native(&self) {
        if let Some(handle) = self.release_native() { handle.retire(); }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.retire_native();
    }
}

struct OpeningOutput {
    request: Option<OutputRequest>,
    preparation: Arc<SpeakerPreparation>,
    result: Receiver<Result<Speakers, String>>,
    worker: Option<JoinHandle<()>>,
}

impl OpeningOutput {
    fn begin(request: OutputRequest, expected:Option<DeviceRoute>, backend: Arc<dyn Backend>, shared: Arc<Shared>) -> Result<Self, (OutputRequest, String)> {
        let preparation = Arc::new(SpeakerPreparation::default());
        let worker_preparation = preparation.clone();
        let device = request.device.clone();
        let generation = request.generation;
        {
            let mut gate = shared.output.lock().unwrap_or_else(|p| p.into_inner());
            if gate.stopped || shared.retired.load(Ordering::Acquire) || gate.latest_request != generation
                || (request.recovery && !gate.media_online)
            {
                return Err((request, "speaker selection superseded".into()));
            }
            gate.cancel_opening();
            gate.opening = Some((generation, Arc::downgrade(&preparation)));
        }
        let (tx, result) = mpsc::channel();
        // Backend startup and graph readback are bounded but can take seconds.
        // Keep receiving/mixing on the old route and service mute/revoke barriers.
        let worker = std::thread::Builder::new().name("voice-output-selection".into()).spawn(move || {
            let prepared = (|| {
                let cancel = &worker_preparation.cancelled;
                if cancel.load(Ordering::Acquire) { return Err("speaker selection superseded".into()); }
                let stream = backend.open_call_output_pinned_candidate(device.as_deref(),expected.as_ref(),
                    speaker_pull(shared,generation),cancel)?;
                let retirement=stream.output_retirement().ok_or("speaker backend has no synchronous retirement handle")?;
                if !worker_preparation.attach(&retirement) { return Err("speaker selection superseded".into()); }
                let route = match stream.confirm_output_route(cancel) {
                    Ok(route) if expected.as_ref().is_none_or(|pin| pin == &route)
                        && device.as_deref().is_none_or(|id| id == route.id.as_str())
                        && !route.id.is_empty() && route.serial != 0 && route.instance != 0 => route,
                    result => {
                        // A failed second stage seals the already-open endpoint
                        // before its destructor can block, without masking the error.
                        worker_preparation.retire_native();
                        return Err(result.err().unwrap_or_else(||
                            "speaker route identity did not match the requested device".into()));
                    }
                };
                if cancel.load(Ordering::Acquire) { return Err("speaker selection superseded".into()); }
                Ok(Speakers { generation,stream,route,retirement })
            })();
            let _ = tx.send(prepared);
        });
        match worker {
            Ok(worker) => Ok(Self { request: Some(request), preparation, result, worker: Some(worker) }),
            Err(error) => Err((request, error.to_string())),
        }
    }
}

impl Drop for OpeningOutput {
    fn drop(&mut self) {
        self.preparation.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Retry only an output selection that was proved and activated. Every
/// restart is a fresh silent candidate under the existing generation gate.
struct OutputRecovery {
    generation: u64,
    request: Option<u64>,
    device: Option<String>,
    attempts: usize,
    not_before: Option<Instant>,
    active_since: Option<Instant>,
    active_generation: Option<u64>,
    last_active_route:Option<DeviceRoute>,
    watch_seen:Vec<DeviceRoute>,
    watch_after:Option<Instant>,
    expected_route:Option<DeviceRoute>,
}

impl OutputRecovery {
    fn new(request: &OutputRequest, now: Instant) -> Self {
        Self {
            generation: request.generation,
            request: request.request,
            device: request.device.clone(),
            attempts: 0,
            not_before: None,
            active_since: Some(now),
            active_generation: Some(request.generation),
            last_active_route:None,watch_seen:Vec::new(),watch_after:None,expected_route:None,
        }
    }

    fn accept_active(&mut self, generation:u64,route:DeviceRoute,now:Instant){
        self.active_since=Some(now);
        self.active_generation=Some(generation);
        if !self.watch_seen.contains(&route)&&self.watch_seen.len()<OUTPUT_ROUTE_WATCH_LIMIT{
            self.watch_seen.push(route.clone());
        }
        self.last_active_route=Some(route);
        self.watch_after=None;
        self.expected_route=None;
    }

    fn schedule(&mut self, now: Instant) {
        // A briefly live pipe does not reset the retry budget when it flaps.
        if self.active_since.take().is_some_and(|at| now.saturating_duration_since(at) >= OUTPUT_RETRY_REARM) {
            self.attempts = 0;
            self.watch_seen.clear();
            if let Some(route)=&self.last_active_route {self.watch_seen.push(route.clone());}
            self.expected_route=None;
        }
        self.active_generation=None;
        self.not_before = OUTPUT_RETRY_DELAYS.get(self.attempts).map(|delay| now + *delay);
        self.watch_after=if self.not_before.is_none(){Some(now+OUTPUT_ROUTE_WATCH_PERIOD)}else{None};
    }

    fn watch_current(&self,gate:&OutputGate)->bool{
        !gate.stopped&&gate.media_online&&gate.active.is_none()&&gate.latest_request==self.generation
            && self.active_generation.is_none()&&self.not_before.is_none()
            && self.attempts>=OUTPUT_RETRY_DELAYS.len()
            && self.watch_seen.len()<OUTPUT_ROUTE_WATCH_LIMIT
    }

    fn watch_due(&self,gate:&OutputGate,now:Instant)->bool{
        self.watch_current(gate)&&self.watch_after.is_some_and(|at|now>=at)
    }

    fn observe_new_route(&mut self,gate:&OutputGate,route:DeviceRoute,now:Instant)->bool{
        if !self.watch_current(gate)||route.id.is_empty()||route.serial==0||route.instance==0
            || self.device.as_ref().is_some_and(|id|id!=&route.id)
            || self.last_active_route.as_ref()==Some(&route)||self.watch_seen.contains(&route){
            return false;
        }
        // A valid new service identity can rearm the exhausted budget once.
        // Retain the original explicit/default preference and pin every
        // attempt in this additional budget to the exact observed route.
        self.watch_seen.push(route.clone());
        self.expected_route=Some(route);
        self.attempts=0;
        self.watch_after=None;
        self.not_before=Some(now);
        true
    }

    fn reserve(&mut self, gate: &mut OutputGate, now: Instant) -> Option<OutputRequest> {
        if gate.stopped || !gate.media_online || gate.active.is_some()
            || gate.latest_request != self.generation || now < self.not_before? {
            return None;
        }
        let generation = self.generation.checked_add(1)?;
        gate.latest_request = generation;
        self.generation = generation;
        self.attempts += 1;
        self.not_before = None;
        Some(OutputRequest { generation, request: self.request, device: self.device.clone(), recovery: true })
    }
}

struct OutputRouteWatch {
    generation:u64,
    cancelled:Arc<AtomicBool>,
    result:Receiver<Result<DeviceRoute,String>>,
    worker:Option<JoinHandle<()>>,
}
impl OutputRouteWatch {
    fn begin(generation:u64,device:Option<String>,backend:Arc<dyn Backend>)->Option<Self>{
        let cancelled=Arc::new(AtomicBool::new(false));
        let stop=cancelled.clone();
        let (tx,result)=mpsc::channel();
        let worker=std::thread::Builder::new().name("voice-output-observe".into()).spawn(move||
            {let _=tx.send(backend.observe_output_route(device.as_deref(),&stop));}).ok()?;
        Some(Self{generation,cancelled,result,worker:Some(worker)})
    }
}
impl Drop for OutputRouteWatch {
    fn drop(&mut self){
        self.cancelled.store(true,Ordering::Release);
        if let Some(worker)=self.worker.take(){let _=worker.join();}
    }
}

#[derive(Default)]
struct OutputSwitch {
    changed: Option<OnOutputChanged>,
    active: Option<Speakers>,
    pending: Option<OutputRequest>,
    opening: Option<OpeningOutput>,
    unavailable_reported: bool,
    recovers_output: bool,
    recovery: Option<OutputRecovery>,
    route_watch:Option<OutputRouteWatch>,
}

impl OutputSwitch {
    fn enqueue(&mut self, request: OutputRequest, on_event: &OnEvent) {
        if let Some(watch)=&self.route_watch{watch.cancelled.store(true,Ordering::Release);}
        // Keep a dormant plan only for an actually surviving old activation.
        // The newer generation blocks reserve. Ordinary terminal failure
        // still supersedes it; transport loss can retire the uncommitted
        // proposal without forgetting the confirmed old route's budget.
        if self.active.as_ref().is_none_or(|active|self.recovery.as_ref()
            .is_none_or(|plan|plan.active_generation!=Some(active.generation))) {
            self.recovery=None;
        }
        if let Some(previous) = self.pending.replace(request) {
            previous.report(Err("speaker selection superseded".into()), on_event);
        }
    }

    fn no_speakers(&mut self, error: String, on_event: &OnEvent) {
        if self.active.is_none() && !self.unavailable_reported {
            self.unavailable_reported = true;
            on_event(EngineEvent::NoSpeakers(error));
        }
    }

    fn retire_if_invalid(&mut self, shared: &Shared, on_event: &OnEvent) {
        let Some(active) = &self.active else { return; };
        let fault = active.stream.failure().or_else(|| {
            (active.stream.route().as_ref() != Some(&active.route))
                .then(|| "confirmed speaker route is no longer available".to_owned())
        });
        if let Some(error) = fault {
            let generation = active.generation;
            self.retire(shared);
            self.schedule_recovery(generation);
            self.no_speakers(error, on_event);
        }
    }

    fn schedule_recovery(&mut self, generation: u64) {
        if let Some(recovery) = &mut self.recovery && (recovery.generation == generation || recovery.active_generation==Some(generation)) {
            recovery.schedule(Instant::now());
        }
    }

    fn retire(&mut self, shared: &Shared) {
        drop(self.take_retired(shared));
    }

    // Seal and unpublish the exact live route before handing ownership of the
    // native stream to the caller. Its destructor may block.
    fn take_retired(&mut self, shared: &Shared) -> Option<Speakers> {
        let mut output = shared.output.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(active) = &self.active {
            // A stale worker may only retire its own exact handle; never clear
            // a different published generation as a side effect.
            if output.retire_generation(active.generation) {
                shared.receive.lock().unwrap_or_else(|p| p.into_inner()).set_output_ready(false);
            } else {
                active.retirement.retire();
            }
        }
        drop(output);
        let old = self.active.take();
        if old.is_some() && let Some(changed) = &self.changed { changed(); }
        old
    }

    fn transport_lost(&mut self, shared:&Shared) {
        if let Some(watch)=&self.route_watch{watch.cancelled.store(true,Ordering::Release);}
        let retired = {
            let mut gate=shared.output.lock().unwrap_or_else(|p|p.into_inner());
            gate.media_online=false;
            let retired=gate.pending_selection.take().filter(|&generation|generation==gate.latest_request);
            if retired.is_some() {
                // No ordinary uncommitted candidate may cross Lost+Back.
                gate.latest_request=gate.latest_request.wrapping_add(1);
                if let Some(plan)=self.recovery.as_mut()
                    && gate.active.as_ref().is_some_and(|active|
                        active.retirement.is_live() && plan.active_generation==Some(active.generation)) {
                    // Retain the old confirmed route, prior active_since and
                    // spent attempts. Future retries reserve a new generation.
                    plan.generation=gate.latest_request;
                } else {
                    self.recovery=None;
                }
            }
            retired
        };
        if let Some(opening)=&self.opening && opening.request.as_ref().is_some_and(|request|
            request.recovery || retired==Some(request.generation)) {
            opening.preparation.cancel();
        }
    }

    fn unready(&mut self, request:&OutputRequest, error:String, shared:&Shared, on_event:&OnEvent)
        -> Result<Option<DeviceRoute>,String> {
        // A failed candidate never owns the mixer. A live old activation
        // suppresses NoSpeakers; a lost recovery consumes its existing slot
        // and schedules the remaining budget with the original delay.
        self.retire_if_invalid(shared,on_event);
        // Recheck before scheduling: a newer selection or retirement can
        // arrive just after the candidate's gate was released.
        {
            let gate=shared.output.lock().unwrap_or_else(|p|p.into_inner());
            if shared.retired.load(Ordering::Acquire) || gate.stopped
                || gate.latest_request!=request.generation {
                return Err("speaker selection superseded".into());
            }
            if request.recovery { self.schedule_recovery(request.generation); }
            else { self.recovery=None; }
        }
        self.no_speakers(error.clone(),on_event);
        Err(error)
    }

    fn finish(&mut self, request: OutputRequest, prepared: Result<Speakers, String>, shared: &Shared, on_event: &OnEvent) {
        self.retire_if_invalid(shared, on_event);
        let mut gate = shared.output.lock().unwrap_or_else(|p| p.into_inner());
        if shared.retired.load(Ordering::Acquire) || gate.stopped || gate.latest_request != request.generation {
            drop(gate);
            drop(prepared);
            request.report(Err("speaker selection superseded".into()), on_event);
            return;
        }
        if request.recovery && !gate.media_online {
            self.schedule_recovery(request.generation);
            drop(gate);
            drop(prepared);
            return;
        }
        if gate.pending_selection==Some(request.generation) { gate.pending_selection=None; }
        let result = match prepared {
            Ok(candidate) if candidate.generation==request.generation
                && (!request.recovery||self.recovery.as_ref().and_then(|plan|plan.expected_route.as_ref())
                    .is_none_or(|pin|pin==&candidate.route))
                && candidate.stream.failure().is_none() && candidate.stream.route().as_ref() == Some(&candidate.route) => {
                let route = candidate.route.clone();
                if !gate.activate(request.generation,request.request,route.clone(),candidate.retirement.clone()){
                    let lost = !shared.retired.load(Ordering::Acquire) && !gate.stopped
                        && gate.latest_request==request.generation
                        && gate.active_generation()!=Some(request.generation);
                    drop(gate);
                    drop(candidate);
                    let failure=if lost {
                        self.unready(&request,"confirmed speaker route was lost before activation".into(),shared,on_event)
                    } else { Err("speaker selection superseded".into()) };
                    request.report(failure,on_event);
                    return;
                }
                // A valid replacement owns a new receiving epoch even when
                // the previous output remained healthy during the proposal.
                // Clear queued/predictor PCM, preserving stream replay floors.
                shared.receive.lock().unwrap_or_else(|p| p.into_inner()).activate_output();
                let old = self.active.replace(candidate);
                drop(gate);
                self.unavailable_reported = false;
                let now = Instant::now();
                if request.recovery {
                    if let Some(recovery) = &mut self.recovery {
                        recovery.accept_active(request.generation,route.clone(),now);
                    }
                } else if self.recovers_output {
                    let mut recovery=OutputRecovery::new(&request,now);
                    recovery.accept_active(request.generation,route.clone(),now);
                    self.recovery=Some(recovery);
                }
                if let Some(changed) = &self.changed { changed(); }
                drop(old);
                Ok(Some(route))
            }
            unready => {
                drop(gate);
                let error = match unready {
                    Err(error) => error,
                    Ok(_) => "confirmed speaker route was lost before activation".into(),
                };
                self.unready(&request,error,shared,on_event)
            }
        };
        request.report(result, on_event);
    }

    fn poll_route_watch(&mut self,backend:&Arc<dyn Backend>,shared:&Shared){
        // Exact generation and transport status are rechecked both before
        // launching a read and after accepting its receipt. Lost+Back, a new
        // user choice, and Leave all cancel old observations.
        let now=Instant::now();
        let current=|plan:&OutputRecovery| {
            let gate=shared.output.lock().unwrap_or_else(|p|p.into_inner());
            !shared.retired.load(Ordering::Acquire)&&plan.watch_current(&gate)
        };
        if let Some(watch)=self.route_watch.as_ref(){
            let valid=!watch.cancelled.load(Ordering::Acquire)
                && self.pending.is_none()&&self.opening.is_none()&&self.active.is_none()
                && self.recovery.as_ref().is_some_and(|plan|plan.generation==watch.generation&&current(plan));
            if !valid {drop(self.route_watch.take());return;}
            let observed=match watch.result.try_recv(){
                Ok(result)=>Some(result),
                Err(mpsc::TryRecvError::Disconnected)=>Some(Err("voice output observation stopped".into())),
                Err(mpsc::TryRecvError::Empty)=>None,
            };
            if let Some(result)=observed{
                let Some(watch)=self.route_watch.take()else{return;};
                let generation=watch.generation;
                let cancelled=watch.cancelled.load(Ordering::Acquire);
                drop(watch);
                if !cancelled&&let Some(plan)=self.recovery.as_mut().filter(|p|p.generation==generation){
                    let gate=shared.output.lock().unwrap_or_else(|p|p.into_inner());
                    if !shared.retired.load(Ordering::Acquire)&&plan.watch_current(&gate){
                        plan.watch_after=Some(now+OUTPUT_ROUTE_WATCH_PERIOD);
                        if let Ok(route)=result{plan.observe_new_route(&gate,route,now);}
                    }
                }
            }
            return;
        }
        if !backend.can_observe_output_route()||self.pending.is_some()||self.opening.is_some()||self.active.is_some(){return;}
        if let Some(plan)=self.recovery.as_mut(){
            let due={
                let gate=shared.output.lock().unwrap_or_else(|p|p.into_inner());
                !shared.retired.load(Ordering::Acquire)&&plan.watch_due(&gate,now)
            };
            if due{
                plan.watch_after=Some(now+OUTPUT_ROUTE_WATCH_PERIOD);
                self.route_watch=OutputRouteWatch::begin(plan.generation,plan.device.clone(),backend.clone());
            }
        }
    }

    fn poll(&mut self, backend: &Arc<dyn Backend>, shared: &Arc<Shared>, on_event: &OnEvent) {
        self.retire_if_invalid(shared, on_event);
        let (latest, online) = {
            let gate = shared.output.lock().unwrap_or_else(|p| p.into_inner());
            ((!gate.stopped).then_some(gate.latest_request), gate.media_online)
        };
        if let Some(opening) = &self.opening {
            if opening.request.as_ref().is_some_and(|request|
                Some(request.generation) != latest || (request.recovery && !online)) {
                opening.preparation.cancel();
            }
            let ready = match opening.result.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("speaker selection worker stopped".into())),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(mut result) = ready {
                let mut opening = self.opening.take().expect("polled opening");
                let request = opening.request.take().expect("opening request");
                if request.recovery && opening.preparation.cancelled.load(Ordering::Acquire) {
                    // Even if transport came back before the worker returned,
                    // a cancelled candidate cannot own the new media epoch.
                    result = Err("voice output recovery was interrupted".into());
                }
                // Keep the pending handle reachable across this last handoff.
                self.finish(request, result, shared, on_event);
                drop(opening);
            }
        }
        self.poll_route_watch(backend,shared);
        // Bounded one in-flight proposal, native cancellation releases the old
        // candidate quickly. Never try an intermediate request once superseded.
        if self.opening.is_none() {
            let request = self.pending.take().or_else(|| {
                let mut gate = shared.output.lock().unwrap_or_else(|p| p.into_inner());
                if shared.retired.load(Ordering::Acquire) { return None; }
                self.recovery.as_mut()?.reserve(&mut gate, Instant::now())
            });
            if let Some(request) = request {
                let current = {
                    let gate = shared.output.lock().unwrap_or_else(|p| p.into_inner());
                    !gate.stopped && gate.latest_request == request.generation
                        && !shared.retired.load(Ordering::Acquire)
                };
                if current {
                    let expected=request.recovery.then(||self.recovery.as_ref()
                        .filter(|plan|plan.generation==request.generation)
                        .and_then(|plan|plan.expected_route.clone())).flatten();
                    match OpeningOutput::begin(request, expected, backend.clone(), shared.clone()) {
                        Ok(opening) => self.opening = Some(opening),
                        Err((request, error)) => self.finish(request, Err(error), shared, on_event),
                    }
                } else {
                    request.report(Err("speaker selection superseded".into()), on_event);
                }
            }
        }
    }
}

struct AudioSender {
    encoder: Option<Encoder>,
    seq: u64,
    origin: Instant,
    base_time: u32,
    last_samples: Option<u64>,
    gain: f32,
    processing: InputProcessor,
    installed_processing: Option<Arc<InputProcessingConfig>>,
    last_speech: Option<PcmTime>,
}
impl AudioSender {
    fn new(gain: f32, ssrc: u32) -> Self {
        Self { encoder: None, seq: (ssrc as u64 ^ std::process::id() as u64) & 0x3fff,
            origin: Instant::now(), base_time: ssrc.rotate_left(13), last_samples: None,
            gain: finite_gain(gain), processing: InputProcessor::default(), installed_processing: None, last_speech: None }
    }
    fn begin(&mut self) -> Result<(), String> {
        self.clear();
        self.encoder = Some(Encoder::new()?);
        Ok(())
    }
    fn clear(&mut self) {
        self.encoder = None;
        self.last_speech = None;
        self.processing.reset();
    }
    fn set_processing(&mut self, config: InputProcessingConfig) {
        // An equal-value replacement is still a different operation.
        self.installed_processing = None;
        self.processing.configure(config);
        self.installed_processing = Some(Arc::new(config));
    }
    fn talking_at(&self, now: PcmTime) -> bool {
        self.last_speech.is_some_and(|speech| !now.exceeds(speech, TALKING_HOLD))
    }
    // Called only under the same gate+PTT lock as the transport's bounded step.
    fn frame(&mut self, frame: &CapturedFrame, transport: &mut dyn Transport) -> Result<(), String> {
        let mut out = frame.pcm;
        self.processing.process(&mut out, self.gain);
        let power: f32 = out.iter().map(|s| s * s).sum();
        let mut packet = [0u8; 500];
        let Some(encoder) = self.encoder.as_mut() else { return Err("voice encoder not open".into()); };
        let n = encoder.encode(&out, &mut packet)?;
        // RTP wall clock remains monotonic across mute/PTT epochs. No silence
        // keepalive is generated outside permission, not even synthetic DTX.
        let elapsed = (self.origin.elapsed().as_micros() * 48 / 1000).min(u64::MAX as u128) as u64;
        let samples = self.last_samples.map_or(elapsed, |last| elapsed.max(last.saturating_add(FRAME as u64)));
        if let Some(last)=self.last_samples && samples.saturating_sub(last) >= (1u64<<31) { return Err("voice RTP clock requires a new connection".into()); }
        self.last_samples=Some(samples);
        let time = self.base_time.wrapping_add(samples as u32);
        if n > packet.len() { return Err("voice encoder output too large".into()); }
        if n != 0 {
            transport.send_audio(self.seq, time, &packet[..n]);
            self.seq = self.seq.wrapping_add(1);
            if (power / FRAME as f32).sqrt() > TALKING_LEVEL {
                // A delayed but still fresh frame cannot extend the lamp
                // as if it had just been captured on this transport poll.
                self.last_speech = Some(frame.captured_at);
            }
        }
        Ok(())
    }
}

/// Invalidate all three levels before the next transport poll. Never proceed
/// if the transport cannot prove the old media queue was destroyed.
fn clear_capture(capture: &mut Option<Capture>, sender: &mut AudioSender,
    transport_epoch: &mut Option<Permit>, transport: &mut dyn Transport) -> Result<Option<InputCaptureProof>, String>
{
    let proof = capture.as_ref().and_then(|c| c.proof.clone());
    if let Some(c) = capture.as_ref() { c.retirement.retire(); }
    drop(capture.take());
    sender.clear();
    if transport_epoch.take().is_some() {
        if let Err(e) = transport.discard_pending() {
            transport.close();
            return Err(e);
        }
    }
    Ok(proof)
}

fn run(mut transport: Box<dyn Transport>, config: EngineConfig, backend: Box<dyn Backend>,
    shared: Arc<Shared>, controls: Receiver<Control>, on_event: OnEvent, changed: Option<OnOutputChanged>)
{
    let mut sender = AudioSender::new(config.input_gain, transport.ssrc());
    let mut capture: Option<Capture> = None;
    let mut transport_epoch = None;
    let backend: Arc<dyn Backend> = Arc::from(backend);
    let mut pending_input: Option<InputJob> = None;
    let mut opening_input: Option<OpeningInput> = None;
    let mut input_ready = None;
    let mut speakers = OutputSwitch {
        changed,
        pending: Some(OutputRequest { generation: 0, request: None, device: config.output, recovery: false }),
        recovers_output: backend.can_recover_output(),
        ..OutputSwitch::default()
    };
    let started = Instant::now();
    let mut ever_connected = false;
    let mut lost_at = None;
    let mut talking:Option<EngineEvent> = None;
    let mut checked = Instant::now();
    let mut events = Vec::new();
    let mut failure = None;
    let mut barriers = Vec::new();
    let mut applied: Option<(u64, Vec<ReceiveMember>)> = None;

    'worker: loop {
        if shared.retired.load(Ordering::Acquire) { break; }
        while let Ok(c) = controls.try_recv() {
            match c {
                Control::InputGain(g) => {
                    if (sender.gain == 0.0) != (g == 0.0) {
                        // Drop queued PCM and the Opus lookahead at both ends of
                        // hard silence. Keep the authorized stream and RTP clock;
                        // never replay audio captured while the fader was zero.
                        let gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
                        gate.duplex.borrow_mut().clear_history();
                        if let Some(c) = &capture {
                            while c.frames.try_recv().is_ok() {}
                        }
                        if transport_epoch.take().is_some()
                            && let Err(e) = transport.discard_pending() {
                            transport.close(); failure = Some(e); break 'worker;
                        }
                        if sender.encoder.is_some() {
                            if let Err(e) = sender.begin() { failure = Some(e); break 'worker; }
                        } else {
                            sender.clear();
                        }
                    }
                    sender.gain = g;
                }
                Control::InputProcessing(config, reply) => {
                    sender.set_processing(config);
                    if let (Some(reply), Some(installed)) = (reply, &sender.installed_processing) {
                        reply(InputProcessingReadback { owner: Arc::downgrade(&shared),
                            installed: Arc::downgrade(installed) });
                    }
                },
                Control::VerifyMember(proof, reply) => reply(proof.read(&shared, || ()).is_some()),
                Control::Input { selection, request, device } => {
                    if let Some(old) = pending_input.replace(InputJob::Select { selection, request, device }) {
                        old.report_superseded(&on_event);
                    }
                }
                Control::Output(request) => {
                    let current={
                        let gate=shared.output.lock().unwrap_or_else(|p|p.into_inner());
                        !gate.stopped && gate.latest_request==request.generation
                            && gate.pending_selection==Some(request.generation)
                    };
                    if current { speakers.enqueue(request,&on_event); }
                    else {request.report(Err("speaker selection superseded".into()),&on_event);}
                }
                Control::Barrier(ack) => barriers.push(ack),
            }
        }
        // Reap only a finished job before entering the media gate.
        if opening_input.as_ref().is_some_and(OpeningInput::finished) {
            input_ready = opening_input.take().map(OpeningInput::finish);
        }
        let mut next_input = None;
        let mut stale_ready = None;
        let mut selection_events = Vec::new();
        let mut mic_error = None;
        let mut capture_events = Vec::new();
        {
            let mut gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if gate.stop || shared.retired.load(Ordering::Acquire) { break 'worker; }
            // Inspect the exact old pipe even if a key or mute edge already
            // cut its media permit. Dropping it first would hide an observed
            // wake/route fault and let the same grant reopen an identical pin.
            if let Some(e) = capture.as_ref().and_then(|c| capture_fault(&gate, c)) {
                mic_error = Some((gate.capture_context, e));
                gate.revoke();
                shared.reset_key();
            }
            let permit = gate.current();
            if capture.as_ref().map(|c: &Capture| c.permit) != permit || transport_epoch.is_some_and(|e| Some(e) != permit) {
                gate.live_capture = None;
                gate.duplex.get_mut().clear_history();
                match clear_capture(&mut capture, &mut sender, &mut transport_epoch, transport.as_mut()) {
                    Ok(Some(proof)) => capture_events.push(EngineEvent::InputCaptureClosed(proof)),
                    Ok(None) => {}
                    Err(e) => { failure = Some(e); break 'worker; }
                }
            }
            if gate.stop || shared.retired.load(Ordering::Acquire) { break 'worker; }
            // Selection and grant pinning are non-capturing jobs in the same
            // bounded slot. A stale job is cancelled, never joined here.
            if let Some(opening) = &opening_input
                && !opening.job.current(&gate) {
                opening.cancelled.store(true, Ordering::Release);
            }
            if let Some((job, result, cancelled)) = input_ready.take() {
                if cancelled || !job.current(&gate) {
                    if let InputJob::Open(lease, _) = &job && lease.current(&gate) {
                        // Recheck the *same* admitted pin after an interrupted
                        // PTT open. Never adopt a replaced default silently.
                        gate.input_checked = false;
                    }
                    if let InputJob::Select { request: Some(request), device, .. } = job {
                        selection_events.push(EngineEvent::InputDeviceApplied { request, selection: device,
                            result: Err("microphone selection superseded".into()) });
                    }
                    stale_ready = result.ok();
                } else {
                    match job {
                        InputJob::Select { request, device, .. } => {
                            let route = match result {
                                Ok(PreparedInput::Route(route)) => Ok(route),
                                Ok(other) => { stale_ready = Some(other); Err("invalid microphone selection result".into()) }
                                Err(error) => Err(error),
                            };
                            gate.input_pending = false;
                            if let Ok(route) = &route {
                                gate.input = device.clone();
                                gate.input_route = route.clone();
                                gate.input_checked = true;
                            } else if let Err(error) = &route {
                                // A grant arriving during this failed transition
                                // must not silently open the previous device.
                                gate.input_checked = false;
                                gate.revoke();
                                shared.reset_key();
                                selection_events.push(EngineEvent::NoMic(error.clone()));
                            }
                            if let Some(request) = request {
                                selection_events.push(EngineEvent::InputDeviceApplied { request, selection: device, result: route });
                            }
                        }
                        InputJob::Resolve(_) => {
                            let route = match result {
                                Ok(PreparedInput::Route(route)) => Ok(route),
                                Ok(other) => { stale_ready = Some(other); Err("invalid microphone route result".into()) }
                                Err(error) => Err(error),
                            };
                            match route {
                                Ok(route) => { gate.input_route = route; gate.input_checked = true; }
                                Err(error) => {
                                    mic_error = Some((gate.capture_context, error));
                                    gate.revoke(); shared.reset_key();
                                }
                            }
                        }
                        InputJob::Open(lease, permit) => {
                            let mut candidate = None;
                            let result = match result {
                                Ok(PreparedInput::Capture(stream)) => {
                                    let fault = capture_fault(&gate, &stream);
                                    candidate = Some(stream);
                                    match fault { Some(reason) => Err(reason), None => sender.begin() }
                                }
                                Ok(other) => { stale_ready = Some(other); Err("invalid microphone open result".into()) }
                                Err(error) => Err(error),
                            };
                            let context = gate.capture_context;
                            let mut fault = None;
                            let key = gate.key.clone();
                            {
                                let _life = shared.life.lock().unwrap_or_else(|p| p.into_inner());
                                ptt::with_key(key.as_deref(), |key| {
                                    if shared.retired.load(Ordering::Acquire) || gate.permit(key) != Some(permit)
                                        || !lease.current(&gate) {
                                        if lease.current(&gate) { gate.input_checked = false; }
                                        sender.clear();
                                        return;
                                    }
                                    match result {
                                        Ok(()) => {
                                            let mut stream = candidate.take().expect("successful microphone candidate");
                                            if let (Some(context), Some(route)) = (gate.capture_context, stream.pinned_route.clone()) {
                                                let proof = InputCaptureProof { context, permission_generation: permit.generation,
                                                    key_epoch: permit.key_epoch, route };
                                                stream.proof = Some(proof.clone());
                                                gate.live_capture = Some(LiveCapture { proof: proof.clone(), stream: Arc::downgrade(&stream.stream) });
                                                capture_events.push(EngineEvent::InputCaptureOpened(proof));
                                            }
                                            // No queued startup PCM can cross this boundary.
                                            stream.retirement.armed.store(true, Ordering::Release);
                                            capture = Some(stream);
                                        }
                                        Err(error) => {
                                            gate.revoke(); sender.clear();
                                            fault = Some(error);
                                        }
                                    }
                                });
                            }
                            if let Some(error) = fault {
                                mic_error = Some((context, error));
                                shared.reset_key();
                            }
                            if let Some(stream) = candidate { stale_ready = Some(PreparedInput::Capture(stream)); }
                        }
                    }
                }
            }
            if opening_input.is_none() && !shared.retired.load(Ordering::Acquire) {
                if let Some(job) = pending_input.take() {
                    if job.current(&gate) { next_input = Some(job); }
                    else if let InputJob::Select { request: Some(request), device, .. } = job {
                        selection_events.push(EngineEvent::InputDeviceApplied { request, selection: device,
                            result: Err("microphone selection superseded".into()) });
                    }
                }
                if next_input.is_none() && capture.is_none() && !gate.input_pending
                    && gate.consent && gate.joined && gate.connected {
                    let lease = InputLease::from_gate(&gate);
                    if !gate.input_checked {
                        next_input = Some(InputJob::Resolve(lease)); // pin even with PTT released
                    } else if let Some(permit) = gate.current() {
                        next_input = Some(InputJob::Open(lease, permit));
                    }
                }
            }
        }
        // Dispose an uncommitted late stream outside gate/lifetime locks.
        drop(stale_ready);
        if let Some(job) = next_input {
            match OpeningInput::begin(job.clone(), backend.clone(), shared.clone()) {
                Ok(opening) => opening_input = Some(opening),
                Err(error) => input_ready = Some((job, Err(error), false)),
            }
        }
        for event in selection_events { on_event(event); }
        for event in capture_events { on_event(event); }
        if let Some((context, reason)) = mic_error {
            on_event(match context {
                Some(context) => EngineEvent::InputCaptureFault { context, reason },
                None => EngineEvent::NoMic(reason),
            });
        }
        for ack in barriers.drain(..) { let _ = ack.send(()); }
        speakers.poll(&backend, &shared, &on_event);
        refresh_presented_origin(&shared);

        // The final gate is deliberately checked AGAIN immediately before
        // encoding/egress. A key release/re-press between polls changes the
        // permit. Holding both locks through the bounded V5 step linearizes
        // relative to synchronous mute and focused key-up/reset ingress.
        let mut late_closed = None;
        let mut late_error = None;
        // Stamp events with the policy under which the transport step started.
        // ReceivePolicy validates each SSRC's continuous membership and policy
        // interval; a changed/reused SSRC is never attributed to the new one.
        let update = {
            let rx = shared.receive.lock().unwrap_or_else(|p| p.into_inner());
            (applied.as_ref().map(|a| a.0) != Some(rx.version)).then(|| (rx.version, rx.members.clone()))
        };
        if let Some((version, next)) = update {
            if let Some((_, old)) = &applied {
                let keep: Vec<_> = old.iter().filter(|o| next.iter().any(|n| n.same_stream(o))).map(|m| m.ssrc).collect();
                if keep.len() != old.len() { transport.expect_speakers(&keep); }
            }
            transport.expect_speakers(&next.iter().map(|m| m.ssrc).collect::<Vec<_>>());
            applied = Some((version, next));
        }
        let receive_version = applied.as_ref().map(|p| p.0).unwrap_or(0);
        let step = {
            let mut gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if gate.stop || shared.retired.load(Ordering::Acquire) { break 'worker; }
            let _life = shared.life.lock().unwrap_or_else(|p| p.into_inner());
            if shared.retired.load(Ordering::Acquire) { break 'worker; }
            let mut final_fault = None;
            let result = ptt::with_key(gate.key.as_deref(), |key| {
                let permitted = gate.permit(key);
                if transport_epoch.is_some_and(|e| Some(e) != permitted) {
                    transport.discard_pending()?;
                    transport_epoch = None;
                }
                if let Some(c) = capture.as_ref() {
                    if let Some(error) = capture_fault(&gate, c) {
                        final_fault = Some(error);
                        return Ok(());
                    }
                    if Some(c.permit) == permitted
                        && let Some(mut frame) = next_fresh_capture(&c.frames, PcmTime::now())
                    {
                        transport_epoch = permitted;
                        process_duplex(&shared,&gate,c,&mut frame,sender.gain);
                        sender.frame(&frame, transport.as_mut())?;
                    }
                }
                // Encoding may have raced native route retirement. The
                // transport stages encoded bytes until step: purge instead
                // of flushing this or any previously held packet on loss.
                if transport_epoch.is_some()
                    && let Some(error) = capture.as_ref().and_then(|c| capture_fault(&gate, c)) {
                    final_fault = Some(error);
                    return Ok(());
                }
                transport.step(Duration::from_millis(4), &mut events)
            });
            drop(_life);
            if let Some(error) = final_fault {
                late_error = Some((gate.capture_context, error));
                gate.revoke(); shared.reset_key();
                match clear_capture(&mut capture, &mut sender, &mut transport_epoch, transport.as_mut()) {
                    Ok(proof) => late_closed = proof,
                    Err(error) => { failure = Some(error); break 'worker; }
                }
            }
            result
        };
        if let Some(proof) = late_closed { on_event(EngineEvent::InputCaptureClosed(proof)); }
        if let Some((context, reason)) = late_error {
            on_event(match context {
                Some(context) => EngineEvent::InputCaptureFault { context, reason },
                None => EngineEvent::NoMic(reason),
            });
        }
        if let Err(e) = step { failure = Some(e); break; }
        // The offline fixture drives the real capture callback only after the
        // gate and PTT lock from the transport step have been released.
        #[cfg(test)]
        transport.after_step();
        // Leave can seal this worker after step returned but before dispatch.
        // Do not turn an already-drained old batch into fresh transport/device
        // notices or reopen its local media flags. Normal teardown below still
        // posts the exact committed capture's Closed and terminal failure.
        if shared.retired.load(Ordering::Acquire) { break 'worker; }
        let receive_cut = events.iter().any(|e| matches!(e, LinkEvent::Lost | LinkEvent::Back));
        if receive_cut {
            // Clear before processing *any* audio in the mixed boundary
            // batch, even if Back would otherwise make a later event live.
            shared.revise_receive(|rx| rx.discard_boundary_batch(receive_version, &events));
        }
        for e in events.drain(..) {
            // A previous edge can itself wake the actor and retire this call.
            if shared.retired.load(Ordering::Acquire) { break 'worker; }
            match e {
                LinkEvent::Connected => {
                    if !ever_connected {
                        shared.gate.lock().unwrap_or_else(|p| p.into_inner()).connected = true;
                        ever_connected = true;
                        lost_at = None;
                        speakers.retire_if_invalid(&shared, &on_event);
                        shared.output.lock().unwrap_or_else(|p| p.into_inner()).media_online = true;
                        on_event(EngineEvent::Connected);
                    }
                }
                LinkEvent::Audio { ssrc, seq, payload } => {
                    if !receive_cut && ever_connected && lost_at.is_none() {
                        let mut rx = shared.receive.lock().unwrap_or_else(|p| p.into_inner());
                        if !shared.retired.load(Ordering::Acquire) {
                            rx.receive(receive_version, ssrc, seq, &payload);
                        }
                    }
                }
                LinkEvent::Lost => {
                    if lost_at.is_some() { continue; }
                    lost_at = Some(Instant::now());
                    speakers.transport_lost(&shared);
                    // No implicit consent survives a transport loss, even if ICE
                    // later recovers. Release input + queued speech at this edge.
                    let was_granted = {
                        let mut gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
                        let granted = gate.consent;
                        gate.connected = false;
                        gate.retire_input_selection();
                        if gate.last_capture_context.is_some() { gate.lost_capture_context=gate.last_capture_context; }
                        gate.revoke(); shared.reset_key(); granted
                    };
                    // Cancel at Lost itself, before a Back in the same batch.
                    // Queued results also fail the exact selection/grant gate.
                    if let Some(opening)=&opening_input {
                        opening.cancelled.store(true,Ordering::Release);
                    }
                    let cleared = clear_capture(&mut capture, &mut sender, &mut transport_epoch, transport.as_mut());
                    // The whole transport boundary batch was retired above.
                    on_event(EngineEvent::MediaLost);
                    match cleared {
                        Ok(Some(proof)) => on_event(EngineEvent::InputCaptureClosed(proof)),
                        Ok(None) => {}
                        Err(e) => { failure = Some(e); break 'worker; }
                    }
                    // Closed confirms the old stream really shut down. A
                    // device warning after Leave is not a state of any live room.
                    if was_granted && !shared.retired.load(Ordering::Acquire) {
                        on_event(EngineEvent::NoMic("Voice connection lost; microphone permission cleared".into()));
                    }
                }
                LinkEvent::Back => {
                    if ever_connected && lost_at.take().is_some() {
                        // Preserve the revoked consent/join/mute flags.
                        shared.gate.lock().unwrap_or_else(|p| p.into_inner()).connected = true;
                        // Reconfirm the surviving stream before making it observable again.
                        speakers.retire_if_invalid(&shared, &on_event);
                        shared.output.lock().unwrap_or_else(|p| p.into_inner()).media_online = true;
                        on_event(EngineEvent::MediaBack);
                    }
                }
            }
        }
        if !ever_connected && started.elapsed() > CONNECT_TIMEOUT {
            failure = Some(transport.how_far()); break;
        }
        if lost_at.is_some_and(|t: Instant| t.elapsed() > LOST_TIMEOUT) {
            failure = Some("the connection to the voice server was lost".into()); break;
        }
        if checked.elapsed() >= Duration::from_millis(100) {
            checked = Instant::now();
            let Some(now) = shared.with_talking_generation(|generation, rx, permit| {
                // The sender's talk hangover belongs to the permit of the
                // frame that produced it, not a later mute/unmute or PTT press.
                let sampled_at = PcmTime::now();
                let me = sender.talking_at(sampled_at) && permit.is_some() && permit == transport_epoch
                    && (rx.scope.is_none() || generation.capture_live);
                rx.talking_event_at(me, generation, sampled_at.monotonic)
            }) else { continue; };
            // Preserve legacy initial-empty behaviour, but send the complete
            // scoped initial/changed roster even when nobody is talking.
            let initial_legacy_empty=talking.is_none() && matches!(&now,EngineEvent::Talking(ids) if ids.is_empty());
            if !initial_legacy_empty && talking.as_ref()!=Some(&now){
                talking=Some(now.clone());
                on_event(now);
            }
        }
    }

    // Signal *all* pending native work before any destructor can wait on one
    // of them. A late, uncommitted result has never owned media.
    if let Some(opening) = &opening_input {
        opening.cancelled.store(true, Ordering::Release);
    }
    if let Some(opening) = &speakers.opening {
        opening.preparation.cancel();
    }
    if let Some(watch) = &speakers.route_watch {
        watch.cancelled.store(true, Ordering::Release);
    }
    {
        let mut gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
        gate.revoke(); gate.connected = false; gate.stop = true;
    }
    shared.retire();
    let retired_proof = capture.as_ref().and_then(|c| c.proof.clone());
    sender.clear(); transport.close();
    // Control barriers promise teardown of *committed capture* and queued
    // egress. Neither requires waiting for a speaker, probe or input candidate.
    drop(capture.take());
    for ack in barriers { let _ = ack.send(()); }
    drop(controls); // disconnect racing requests before any external callback
    let retired_output = speakers.take_retired(&shared);
    if let Some(proof) = retired_proof { on_event(EngineEvent::InputCaptureClosed(proof)); }
    // The original scoped callback observes this transport's terminal state,
    // not proof of native cleanup. No callbacks are posted after this point.
    if let Some(e) = failure { on_event(EngineEvent::Failed(e)); }
    drop(retired_output);
    drop(speakers);
    drop(opening_input); // keep ownership; synchronous reap, no detached opener
}

/// Maps stream numbers to account ids (Steam supplies the authenticated mapping).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roster(HashMap<u32, u32>);
impl Roster {
    pub fn set(&mut self, pairs: impl IntoIterator<Item = (u32,u32)>) { self.0 = pairs.into_iter().collect(); }
    pub fn ssrcs(&self) -> Vec<u32> { let mut v: Vec<u32> = self.0.keys().copied().collect(); v.sort_unstable(); v }
    pub fn account(&self, ssrc: u32) -> Option<u32> { self.0.get(&ssrc).copied() }
    pub fn ssrc_of(&self, account: u32) -> Option<u32> { self.0.iter().find(|(_,a)| **a == account).map(|(s,_)| *s) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{OnFrame, Pull};
    use crate::codec::{rms, synthetic_speech};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // No system devices, raw input, real sockets, or server credentials.
    #[test]
    fn w52_capture_queue_never_replays_pcm_after_worker_stall() {
        let (tx, frames) = mpsc::sync_channel(QUEUE_FRAMES);
        let start = PcmTime::now();
        let at = |offset| PcmTime { monotonic: start.monotonic + offset, wall: start.wall + offset };
        let resumed = at(CAPTURE_QUEUE_MAX_AGE + Duration::from_millis(20));
        let enqueue = |captured_at, sample| {
            tx.try_send(CapturedFrame { captured_at, pcm: [sample; FRAME] }).is_ok()
        };

        // A two-frame FIFO can stay full of old PCM while input keeps coming.
        assert!(enqueue(start, 0.25));
        assert!(enqueue(at(Duration::from_millis(20)), 0.5));
        assert!(!enqueue(resumed, 0.75));
        assert!(next_fresh_capture(&frames, resumed).is_none());

        // No synthetic silence or stale samples are sent in place of the drop.
        // An old head does not delay an already-queued fresh frame another poll.
        assert!(enqueue(start, 0.25));
        assert!(enqueue(resumed, 0.75));
        let next = next_fresh_capture(&frames, resumed).unwrap();
        assert_eq!(next.pcm, [0.75; FRAME]);
        assert!(next_fresh_capture(&frames, resumed).is_none());

        // The OS can pause its monotonic clock while voice PCM is queued.
        assert!(enqueue(resumed, 0.25));
        let sleep = PcmTime { monotonic: resumed.monotonic, wall: resumed.wall + CAPTURE_QUEUE_MAX_AGE };
        assert!(next_fresh_capture(&frames, sleep).is_none());
    }

    // Test seams model a queue that deliberately holds unsent encoded media.
    #[derive(Default)]
    struct FakeState {
        opens: AtomicUsize,
        closes: AtomicUsize,
        steps: AtomicUsize,
        input_inflight: AtomicUsize,
        input_peak: AtomicUsize,
        precommit_pcm: AtomicBool,
        block_input_resolve: AtomicBool,
        release_input_resolve: AtomicBool,
        resolve_entered: AtomicBool,
        resolve_inflight: AtomicUsize,
        writes: AtomicUsize,
        wire: AtomicUsize,
        queue: AtomicUsize,
        purges: AtomicUsize,
        closed: AtomicBool,
        hold: AtomicBool,
        refuse_purge: AtomicBool,
        input_failure: AtomicBool,
        input_serial: AtomicU64,
        input_actual_serial: AtomicU64,
        replace_input_on_enqueue: AtomicU64,
        // Optional two-packet ring, only connecting synthetic test endpoints.
        ring: Mutex<Option<FakeRing>>,
        block_input_open: AtomicBool,
        input_open_entered: AtomicBool,
        release_input_open: AtomicBool,
        fail_released_input_open_once: AtomicBool,
        old_output_entered: AtomicBool,
        release_old_output: AtomicBool,
        events: Mutex<Vec<LinkEvent>>,
        callbacks: Mutex<Vec<OnFrame>>,
        input_lives: Mutex<Vec<Arc<AtomicBool>>>,
        pulls: Mutex<Vec<Pull>>,
        output_lives: Mutex<Vec<Arc<AtomicBool>>>,
        same_output_route: AtomicBool,
        recover_output: bool,
        injection: Mutex<Option<(usize, ControlSender<()>)>>,
        step_boundary: Mutex<Option<(ControlSender<()>, Receiver<()>)>>,
        // An invalid synthetic output candidate can remain inside its real
        // destructor until the test releases it. The committed route is separate.
        candidate_drop: Mutex<Option<(ControlSender<()>, Receiver<()>)>>,
    }
    struct FakeRing {
        peer: std::sync::Weak<FakeState>,
        packets: std::collections::VecDeque<LinkEvent>,
    }
    struct FakeInputFlight<'a>(&'a AtomicUsize);
    impl Drop for FakeInputFlight<'_> {
        fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
    }
    struct FakeAudio(Arc<FakeState>);
    struct FakeStream {
        state: Arc<FakeState>,
        input: bool,
        route: Option<DeviceRoute>,
        live: Option<Arc<AtomicBool>>,
    }
    impl Stream for FakeStream {
        fn route(&self) -> Option<DeviceRoute> {
            let mut route = self.live.as_ref().is_none_or(|live| live.load(Ordering::Acquire))
                .then(|| self.route.clone()).flatten();
            if self.input {
                let actual = self.state.input_actual_serial.load(Ordering::SeqCst);
                if let Some(route) = &mut route && actual != 0 { route.serial = actual; }
            }
            route
        }
        fn retire_output(&self) {
            if let Some(live) = &self.live {
                live.store(false, Ordering::Release);
            }
        }
        fn local_input_retirement(&self) -> Option<OutputRetirement> {
            if !self.input { return None; }
            let live = self.live.clone()?;
            Some(OutputRetirement::new(move || live.store(false, Ordering::Release)))
        }
        fn output_retirement(&self)->Option<OutputRetirement>{
            if self.input{return None;}
            let live=self.live.as_ref()?.clone();
            let observed=live.clone();
            Some(OutputRetirement::with_frame_control(
                move||live.store(false,Ordering::Release), move||observed.load(Ordering::Acquire), ||{}))
        }
    }
    impl Drop for FakeStream {
        fn drop(&mut self) {
            if self.input { self.state.closes.fetch_add(1, Ordering::SeqCst); }
            if !self.input && self.route.as_ref().is_some_and(|r| r.id == "blocked-candidate") {
                let gate = self.state.candidate_drop.lock().unwrap().take();
                if let Some((entered, release)) = gate {
                    let _ = entered.send(());
                    let _ = release.recv(); // sender drop also unblocks on a failing assertion
                }
            }
        }
    }
    impl Backend for FakeAudio {
        fn can_recover_output(&self) -> bool { self.0.recover_output }
        fn resolve_input(&self, id: Option<&str>) -> Result<Option<DeviceRoute>, String> {
            if self.0.block_input_resolve.load(Ordering::SeqCst) {
                self.0.resolve_inflight.fetch_add(1, Ordering::SeqCst);
                let _flight = FakeInputFlight(&self.0.resolve_inflight);
                self.0.resolve_entered.store(true, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(2);
                while !self.0.release_input_resolve.load(Ordering::SeqCst) {
                    if Instant::now() >= deadline { return Err("fake graph read timed out".into()); }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let serial = self.0.input_serial.load(Ordering::SeqCst);
            Ok((serial != 0).then(|| DeviceRoute { id: id.unwrap_or("fake-default").to_owned(), serial, instance: 7 }))
        }
        fn open_input_pinned(&self, id: Option<&str>, pin: Option<&DeviceRoute>, cb: OnFrame) -> Result<Box<dyn Stream>, String> {
            if self.resolve_input(id)?.as_ref() != pin { return Err("fake route was replaced".into()); }
            self.open_input(id, cb)
        }
        fn open_input(&self,id:Option<&str>,mut cb:OnFrame) -> Result<Box<dyn Stream>,String> {
            let n = self.0.input_inflight.fetch_add(1, Ordering::SeqCst) + 1;
            let _flight = FakeInputFlight(&self.0.input_inflight);
            self.0.input_peak.fetch_max(n, Ordering::SeqCst);
            self.0.opens.fetch_add(1,Ordering::SeqCst);
            if self.0.input_failure.load(Ordering::SeqCst) { return Err("fake input failure".into()); }
            if self.0.block_input_open.load(Ordering::SeqCst) {
                self.0.input_open_entered.store(true, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(2);
                while !self.0.release_input_open.load(Ordering::SeqCst) {
                    if Instant::now() >= deadline { return Err("fake input open timed out".into()); }
                    std::thread::sleep(Duration::from_millis(1));
                }
                if self.0.fail_released_input_open_once.swap(false, Ordering::SeqCst) {
                    return Err("fake delayed old capture open failure".into());
                }
            }
            // Model the native readiness frame delivered before open returns.
            if self.0.precommit_pcm.load(Ordering::SeqCst) { cb(&[0.25; FRAME]); }
            // Keep the callback so tests can deliberately deliver stale old-epoch PCM.
            self.0.callbacks.lock().unwrap().push(cb);
            let mut route = self.resolve_input(id)?;
            let actual = self.0.input_actual_serial.load(Ordering::SeqCst);
            if let Some(route) = &mut route && actual != 0 { route.serial = actual; }
            let live = Arc::new(AtomicBool::new(true));
            self.0.input_lives.lock().unwrap().push(live.clone());
            Ok(Box::new(FakeStream { state:self.0.clone(),input:true,route,live:Some(live) }))
        }
        fn open_output(&self,id:Option<&str>,pull:Pull) -> Result<Box<dyn Stream>,String> {
            self.0.pulls.lock().unwrap().push(pull);
            let live = Arc::new(AtomicBool::new(true));
            let mut routes = self.0.output_lives.lock().unwrap();
            routes.push(live.clone());
            let serial = if self.0.same_output_route.load(Ordering::SeqCst) { 82 } else { routes.len() as u64 + 81 };
            drop(routes);
            if matches!(id, Some("old-output" | "denied-output")) {
                self.0.old_output_entered.store(true,Ordering::SeqCst);
                // A faux backend ignored cancellation and may return late;
                // the engine still must never activate the superseded stream.
                let deadline=Instant::now()+Duration::from_secs(2);
                while !self.0.release_old_output.load(Ordering::SeqCst) {
                    if Instant::now() >= deadline { return Err("fake open deadline expired".into()); }
                    std::thread::sleep(Duration::from_millis(2));
                }
                if id == Some("denied-output") { return Err("fake service refused B".into()); }
            }
            // Zero instance rejects just this synthetic candidate at the
            // production route validation, entering Drop on its opener thread.
            let instance = if id == Some("blocked-candidate") { 0 } else { 7 };
            let route=Some(DeviceRoute{id:id.unwrap_or("fake-default-output").to_owned(),serial,instance});
            Ok(Box::new(FakeStream { state:self.0.clone(),input:false,route,live:Some(live) }))
        }
    }
    struct FakeTransport(Arc<FakeState>);
    impl Transport for FakeTransport {
        fn ssrc(&self)->u32 { 1234 }
        fn send_audio(&mut self,seq:u64,_:u32,payload:&[u8]) {
            assert!(!payload.is_empty());
            self.0.writes.fetch_add(1,Ordering::SeqCst);
            self.0.queue.fetch_add(1,Ordering::SeqCst);
            if let Some(ring) = self.0.ring.lock().unwrap().as_mut() && ring.packets.len() < 2 {
                ring.packets.push_back(LinkEvent::Audio { ssrc: 99, seq, payload: payload.to_vec() });
            }
            let replacement = self.0.replace_input_on_enqueue.swap(0, Ordering::SeqCst);
            if replacement != 0 { self.0.input_actual_serial.store(replacement, Ordering::SeqCst); }
        }
        fn expect_speakers(&mut self,_:&[u32]) {}
        fn step(&mut self,_:Duration,events:&mut Vec<LinkEvent>)->Result<(),String>{
            self.0.steps.fetch_add(1, Ordering::SeqCst);
            events.append(&mut self.0.events.lock().unwrap());
            if !self.0.hold.load(Ordering::SeqCst) {
                let count=self.0.queue.swap(0,Ordering::SeqCst);
                self.0.wire.fetch_add(count,Ordering::SeqCst);
                if let Some(ring) = self.0.ring.lock().unwrap().as_mut()
                    && let Some(peer) = ring.peer.upgrade() {
                    peer.events.lock().unwrap().extend(ring.packets.drain(..));
                }
            }
            Ok(())
        }
        fn after_step(&mut self) {
            let injection = self.0.injection.lock().unwrap().take();
            if let Some((index, ack)) = injection {
                let frame = synthetic_speech(7);
                let mut callbacks = self.0.callbacks.lock().unwrap();
                let cb = callbacks.get_mut(index).expect("fake capture callback");
                cb(&frame);
                let _ = ack.send(());
            }
            let boundary = self.0.step_boundary.lock().unwrap().take();
            if let Some((paused, resume)) = boundary {
                let _ = paused.send(());
                let _ = resume.recv_timeout(Duration::from_secs(5));
            }
            // Never sleep while holding the engine's capture gate. Otherwise a
            // Windows scheduling quantum can starve its nonblocking callback.
            std::thread::sleep(Duration::from_millis(1));
        }
        fn discard_pending(&mut self)->Result<(),String>{
            self.0.purges.fetch_add(1,Ordering::SeqCst);
            if self.0.refuse_purge.load(Ordering::SeqCst) { return Err("fake purge failure".into()); }
            if let Some(ring) = self.0.ring.lock().unwrap().as_mut() { ring.packets.clear(); }
            self.0.queue.store(0,Ordering::SeqCst); Ok(())
        }
        fn close(&mut self) {
            if let Some(ring) = self.0.ring.lock().unwrap().as_mut() { ring.packets.clear(); }
            self.0.queue.store(0,Ordering::SeqCst);
            self.0.closed.store(true,Ordering::SeqCst);
        }
        fn how_far(&self)->String {"fake timeout".into()}
    }
    static SERIAL: Mutex<()> = Mutex::new(());
    #[track_caller]
    fn wait_for(mut pred: impl FnMut()->bool) {
        let deadline=Instant::now()+Duration::from_secs(5);
        while Instant::now()<deadline {
            if pred() {return;}
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("bounded voice fixture did not settle");
    }
    fn settle() { std::thread::sleep(Duration::from_millis(35)); }
    fn engine(config:EngineConfig)->(Engine,Arc<FakeState>,Receiver<EngineEvent>) {
        engine_bound(config, None)
    }
    fn engine_bound(config:EngineConfig, scope: Option<ptt::PadCall>)->(Engine,Arc<FakeState>,Receiver<EngineEvent>) {
        engine_bound_observing(config, scope, None)
    }
    fn engine_bound_observing(config:EngineConfig, scope: Option<ptt::PadCall>, changed: Option<OnOutputChanged>)->(Engine,Arc<FakeState>,Receiver<EngineEvent>) {
        engine_with_output_recovery(config, scope, changed, false)
    }

    fn engine_with_output_recovery(config: EngineConfig, scope: Option<ptt::PadCall>,
        changed: Option<OnOutputChanged>, recover_output: bool) -> (Engine, Arc<FakeState>, Receiver<EngineEvent>) {
        let fixture = Arc::new(FakeState { recover_output, ..FakeState::default() });
        fixture.events.lock().unwrap().push(LinkEvent::Connected);
        let (tx,rx)=mpsc::channel();
        let e=Engine::start_bound(Box::new(FakeTransport(fixture.clone())),config,
            Box::new(FakeAudio(fixture.clone())),scope,Box::new(move |event| {let _=tx.send(event);}),changed);
        loop {
            if rx.recv_timeout(Duration::from_secs(5)).unwrap()==EngineEvent::Connected {break;}
        }
        (e,fixture,rx)
    }
    fn authorize(e:&Engine) {
        e.grant_microphone();
        e.set_transmit(true);
        e.set_muted(false);
    }
    fn inject(f: &FakeState, index: usize) {
        // Opens count attempted backend entry, not callback registration.
        wait_for(|| f.callbacks.lock().unwrap().len() > index);
        let (ack, delivered) = mpsc::channel();
        assert!(f.injection.lock().unwrap().replace((index, ack)).is_none());
        delivered.recv_timeout(Duration::from_secs(5)).expect("fake capture callback delivered");
    }
    // Pause between polls without holding the gate or the global PTT state.
    fn pause_voice_worker(f: &FakeState) -> ControlSender<()> {
        let (ready, paused) = mpsc::channel();
        let (resume, resumed) = mpsc::channel();
        assert!(f.step_boundary.lock().unwrap().replace((ready, resumed)).is_none());
        paused.recv_timeout(Duration::from_secs(5)).unwrap();
        resume
    }

    fn pending_frame(f:&FakeState,index:usize) {
        f.hold.store(true,Ordering::SeqCst);
        // A callback may already exist but deliberately be sealed until the
        // candidate commits. Continue driving fresh frames, with the original
        // bounded assertion that actual staged audio must eventually exist.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            inject(f, index);
            let step = f.steps.load(Ordering::SeqCst);
            wait_for(|| f.steps.load(Ordering::SeqCst) > step);
            if f.queue.load(Ordering::SeqCst) > 0 { return; }
        }
        panic!("bounded voice fixture did not stage an admitted frame");
    }

    #[test]
    fn w52_clocked_source_belongs_to_exact_activated_output_and_retires_without_reuse() {
        use crate::audio::presented::PresentedQueue;
        let route=DeviceRoute{id:"synthetic-output".into(),serial:41,instance:12};
        let mut gate=OutputGate{media_online:true,latest_request:7,..Default::default()};
        let ordinary=OutputRetirement::with_frame_control(||{},||true,||{});
        assert!(gate.activate(7,Some(1),route.clone(),ordinary.clone()));
        assert!(gate.active.as_ref().unwrap().presented.is_none());
        assert!(ordinary.presented_source().is_none());
        let q=Arc::new(PresentedQueue::new());
        let clocked=OutputRetirement::with_clocked_frame_control(||{},||true,||{},q.clone());
        assert!(q.begin_window().is_none()); // cannot collect before exact activation and scope
        gate.latest_request=8;
        assert!(!gate.activate(7,Some(2),route.clone(),clocked.clone()));
        assert!(gate.active.as_ref().unwrap().presented.is_none());
        assert!(gate.activate(8,Some(2),route.clone(),clocked.clone()));
        assert!(!ordinary.is_live());
        let active=gate.active.as_ref().unwrap();
        let source=active.presented.as_ref().unwrap();
        assert_eq!(active.route,route);
        assert!(active.tap_generation!=0);
        assert!(Arc::ptr_eq(source,&clocked.presented_source().unwrap()));
        let scope=PresentedScope{capture:proof_context(1),permission:5,key_epoch:6,input_device:(20,12),
            output_device:(41,12),output_generation:8,receive_revision:9,tap_generation:active.tap_generation,selection:1};
        assert!(source.arm_scope(scope));assert!(q.begin_window().is_some());
        assert!(!gate.retire_generation(7));assert!(q.begin_window().is_some());
        assert!(gate.retire_generation(8));assert!(q.begin_window().is_none());
        assert!(!q.arm_scope(scope));assert!(!clocked.is_live());
        let reused=OutputRetirement::with_clocked_frame_control(||{},||true,||{},q);
        assert!(reused.presented_source().is_none());
    }

    fn proof_context(revision: u64) -> InputCaptureContext {
        InputCaptureContext { call: ptt::PadCall { owner: 7, epoch: 8, generation: 9,
            target: ptt::PadTarget::Friend(42) }, setup: 17, settings_revision: 13, capture_revision: revision }
    }
    fn authorize_proof(e: &Engine, context: InputCaptureContext) {
        e.grant_microphone_with_proof(context);
        e.set_transmit(true);
        e.set_muted(false);
    }
    fn next_opened(events: &Receiver<EngineEvent>) -> InputCaptureProof {
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::InputCaptureOpened(proof) => return proof,
                EngineEvent::InputCaptureFault { reason, .. } => panic!("unexpected fixture fault: {reason}"),
                _ => {}
            }
        }
    }

    // Synthetic sink monitor only. It intentionally returns its originally
    // stamped observation (even on a different query) to exercise rejection.
    struct DuplexTestTap {
        stamp: Mutex<Option<Presentation>>,
        short: AtomicBool,
        discards: AtomicUsize,
    }
    impl PresentedReference for DuplexTestTap {
        fn discard(&self) {
            self.discards.fetch_add(1, Ordering::SeqCst);
            self.stamp
                .try_lock()
                .expect("no competing synthetic writer")
                .take();
        }
        fn try_copy(
            &self,
            _: PresentedScope,
            _: PcmTime,
            into: &mut [f32; PLAYED_WINDOW],
        ) -> Option<Presentation> {
            let stamp = (*self.stamp.try_lock().ok()?)?;
            let window = duplex_window();
            let n = PLAYED_WINDOW - (self.short.load(Ordering::SeqCst) as usize);
            into[..n].copy_from_slice(&window[..n]);
            Some(stamp)
        }
    }
    fn duplex_window() -> [f32; PLAYED_WINDOW] {
        let mut s = 64213u32;
        std::array::from_fn(|_| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            ((s >> 8) as f32 / 16777216.0 * 2.0 - 1.0) * 0.23
        })
    }
    #[test]
    fn w52_duplex_sink_receipt_is_distinct_from_pull_and_scoped_to_live_permit() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let ctx = proof_context(816);
        let (e, f, events) = engine_bound(EngineConfig::default(), Some(ctx.call));
        f.input_serial.store(77, Ordering::SeqCst);
        e.set_input_device_scoped(815, Some("fake-choice".into()));
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::InputDeviceApplied {
                    request: 815,
                    result: Ok(Some(_)),
                    ..
                } => break,
                EngineEvent::InputCaptureOpened(_) => {
                    panic!("device selection must not authorize input")
                }
                _ => {}
            }
        }
        authorize_proof(&e, ctx);
        let proof = next_opened(&events);
        wait_for(|| e.with_active_output(|_, _| ()).is_some());
        let resume = pause_voice_worker(&f);
        let (generation, route) = {
            let out = e.shared.output.lock().unwrap();
            let a = out.active.as_ref().unwrap();
            (a.generation, a.route.clone())
        };
        let base = PcmTime::now();
        let at = |ms: u64| PcmTime {
            monotonic: base.monotonic + Duration::from_millis(ms),
            wall: base.wall + Duration::from_millis(ms),
        };
        let cfg = DuplexConfig {
            echo_cancellation: true,
            noise_suppression: false,
        };
        assert!(e.set_duplex_processing(&proof, cfg));
        let apply = |t: PcmTime, samples: [f32; FRAME]| {
            let mut frame = CapturedFrame {
                captured_at: t,
                pcm: samples,
            };
            e.with_duplex_gate(&proof, |g| {
                process_bound_frame(
                    &e.shared,
                    &proof,
                    &mut g.duplex.borrow_mut(),
                    &mut frame,
                    1.0,
                    || t,
                )
            })
            .unwrap();
            frame.pcm
        };
        let read = |t: PcmTime| e.duplex_readback_clock(&proof, || t).unwrap();
        let ref_pcm = duplex_window();
        let mic = std::array::from_fn(|i| 0.6 * ref_pcm[i + PLAYED_WINDOW - FRAME - 7]);
        // Even an actual pull on the current synthetic route has no receipt.
        let mut scratch = [1.0; FRAME];
        f.pulls.lock().unwrap()[0](&mut scratch);
        assert_eq!(apply(at(0), mic), mic);
        assert!(!read(at(0)).echo_applied);
        let tap = Arc::new(DuplexTestTap {
            stamp: Mutex::new(None),
            short: AtomicBool::new(false),
            discards: AtomicUsize::new(0),
        });
        let mut wrong = route.clone();
        wrong.instance += 1;
        assert!(!e.bind_presented_source(generation, &wrong, tap.clone()));
        assert!(e.bind_presented_source(generation, &route, tap.clone()));
        let scope = e.presented_scope_at_render(&proof, generation).unwrap();
        let stamp = Presentation {
            origin: scope,
            sequence: 1,
            window_ended: at(20),
        };
        *tap.stamp.lock().unwrap() = Some(stamp);
        let cleaned = apply(at(20), mic);
        assert_ne!(cleaned, mic);
        assert!(read(at(20)).echo_applied);
        assert!(!read(at(120)).echo_applied); // exact expiry
        assert_eq!(apply(at(40), mic), mic);
        assert!(!read(at(40)).echo_applied); // replay
        tap.short.store(true, Ordering::SeqCst);
        *tap.stamp.lock().unwrap() = Some(Presentation { sequence: 2, window_ended: at(55), ..stamp });
        assert_eq!(apply(at(55), mic), mic);
        assert!(!read(at(55)).echo_applied);
        tap.short.store(false, Ordering::SeqCst);
        for bad in 0..5 {
            let t = 80 + 3 * bad;
            let mut x = Presentation {
                sequence: 2,
                window_ended: at(60),
                ..stamp
            };
            match bad {
                0 => x.origin.input_device.1 += 1,
                1 => x.origin.capture.capture_revision += 1,
                2 => x.origin.output_device.0 += 1,
                3 => x.window_ended = at(t + 1), // future, no timing proof
                _ => x.window_ended = at(0),     // outside inclusive age limit
            }
            *tap.stamp.lock().unwrap() = Some(x);
            assert_eq!(apply(at(t), mic), mic);
            assert!(!read(at(t)).echo_applied);
        }
        assert!(e.bind_presented_source(generation, &route, tap.clone()));
        let rebound = e.presented_scope_at_render(&proof, generation).unwrap();
        assert_ne!(rebound.tap_generation, scope.tap_generation);
        *tap.stamp.lock().unwrap() = Some(Presentation { sequence: 3, window_ended: at(95), ..stamp });
        assert_eq!(apply(at(95), mic), mic);
        assert!(!read(at(95)).echo_applied);
        e.set_deaf(true);
        assert!(tap.stamp.lock().unwrap().is_none());
        assert!(e.presented_scope_at_render(&proof, generation).is_none());
        // NS still works on the authorized stream with no audible output.
        assert!(e.set_duplex_processing(
            &proof,
            DuplexConfig {
                echo_cancellation: false,
                noise_suppression: true
            }
        ));
        let broadband = std::array::from_fn(|i| ref_pcm[i] * 0.12);
        let mut attenuated = broadband;
        for k in 0..8 {
            attenuated = apply(at(100 + 20 * k), broadband);
        }
        assert!(read(at(240)).noise_applied && !read(at(240)).echo_applied);
        let power = |s: &[f32]| s.iter().map(|x| x * x).sum::<f32>();
        assert!(power(&attenuated) > 0.0 && power(&attenuated) < 0.55 * power(&broadband));
        e.set_deaf(false);
        assert!(e.set_duplex_processing(&proof, cfg));
        let fresh = e.presented_scope_at_render(&proof, generation).unwrap();
        assert_ne!(fresh, scope);
        *tap.stamp.lock().unwrap() = Some(Presentation {
            sequence: 3,
            window_ended: at(260),
            ..stamp
        });
        assert_eq!(apply(at(260), mic), mic);
        assert!(!read(at(260)).echo_applied);
        resume.send(()).unwrap();
        e.revoke_microphone();
        assert!(tap.stamp.lock().unwrap().is_none());
        assert!(tap.discards.load(Ordering::SeqCst) > 0);
        assert!(e.duplex_readback(&proof).is_none());
        assert!(!e.set_duplex_processing(&proof, cfg));
    }

    #[test]
    fn m42m_same_endpoint_recovery_fences_old_duplex_edit_and_pcm() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let ctx = proof_context(817);
        let (e, f, events) = engine_with_output_recovery(EngineConfig::default(), Some(ctx.call), None, true);
        wait_for(|| e.with_active_output_generation(|_, _, _| ()).is_some());
        f.same_output_route.store(true, Ordering::SeqCst);
        e.set_output_device_scoped(81, Some("speaker-A".into()));
        while !matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(),
            EngineEvent::OutputDeviceApplied { request: 81, result: Ok(Some(_)), .. }) {}
        f.input_serial.store(77, Ordering::SeqCst);
        e.set_input_device_scoped(815, Some("fake-choice".into()));
        while !matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(),
            EngineEvent::InputDeviceApplied { request: 815, result: Ok(Some(_)), .. }) {}
        authorize_proof(&e, ctx);
        let proof = next_opened(&events);
        let current = || e.with_active_output_generation(|g, request, route| (g, request, route.clone()));
        let (old_generation, request, route) = current().unwrap();
        let selected = DuplexConfig { echo_cancellation: true, noise_suppression: false };
        assert_eq!(e.set_duplex_processing_scoped(&proof, Some(old_generation), selected), Some(true));
        assert!(e.set_receive_members(ctx.call, vec![ReceiveMember {
            who: 42, revision: 1, ssrc: 937, gain: 1.0, muted: false,
        }]));
        let packet = w40_numeric_packet();
        let old_version = {
            let mut rx = e.shared.receive.lock().unwrap();
            let version = rx.version;
            for seq in 1..9 { assert!(rx.receive(version, 937, seq, &packet)); }
            version
        };
        // Lose the speaker pipe before its pending synthetic speech is pulled.
        f.output_lives.lock().unwrap()[1].store(false, Ordering::Release);
        wait_for(|| current().is_some_and(|(g, _, _)| g != old_generation));
        let (new_generation, recovered_request, recovered_route) = current().unwrap();
        assert_eq!((recovered_request, recovered_route), (request, route));
        assert_eq!(w17_sample_output(&f, 1), [0.0; FRAME]);
        assert_eq!(w17_sample_output(&f, 2), [0.0; FRAME]);
        // A queued setting referring to the same route/request but older pipe
        // cannot mutate the new activation, nor can a delayed no-output edit.
        assert_eq!(e.set_duplex_processing_scoped(&proof, Some(old_generation), DuplexConfig::default()), None);
        assert_eq!(e.set_duplex_processing_scoped(&proof, None, DuplexConfig::default()), None);
        assert_eq!(e.duplex_readback(&proof).unwrap().selected, selected);
        assert_eq!(e.set_duplex_processing_scoped(&proof, Some(new_generation), DuplexConfig::default()), Some(true));
        assert_eq!(e.duplex_readback(&proof).unwrap().selected, DuplexConfig::default());
        {
            let mut rx = e.shared.receive.lock().unwrap();
            let version = rx.version;
            assert_ne!(old_version, version);
            for seq in 9..17 {
                assert!(!rx.receive(old_version, 937, seq, &packet));
                assert!(rx.receive(version, 937, seq, &packet));
            }
        }
        // The stale proxy still cannot consume current PCM.
        assert_eq!(w17_sample_output(&f, 1), [0.0; FRAME]);
        wait_for(|| rms(&w17_sample_output(&f, 2)) > 0.001);
        f.events.lock().unwrap().extend([LinkEvent::Lost, LinkEvent::Back]);
        while !matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(), EngineEvent::MediaBack) {}
        assert_eq!(e.set_duplex_processing_scoped(&proof, Some(new_generation), selected), None);
        authorize_proof(&e, proof_context(818));
        let replacement = next_opened(&events);
        assert_eq!(e.set_duplex_processing_scoped(&replacement, Some(new_generation), selected), Some(true));
        assert!(!e.duplex_readback(&replacement).unwrap().echo_applied);
        assert_eq!(e.set_duplex_processing_scoped(&proof, Some(new_generation), DuplexConfig::default()), None);
        assert_eq!(e.duplex_readback(&replacement).unwrap().selected, selected);
    }

    #[test]
    fn w52_duplex_timebase_rejects_backward_future_and_suspend() {
        let t = PcmTime::now();
        let later = |mono, wall| PcmTime {
            monotonic: t.monotonic + Duration::from_millis(mono),
            wall: t.wall + Duration::from_millis(wall),
        };
        assert!(timely(later(15, 15), t, MATCH_AGE));
        assert!(!timely(t, later(1, 1), MATCH_AGE));
        assert!(!timely(later(20, 0), t, MATCH_AGE));
        assert!(!timely(later(20, 150), t, MATCH_AGE));
        assert!(!timely(later(60, 60), t, MATCH_AGE));
    }

    #[test]
    fn w27_input_preference_requires_actual_pinned_stream_and_current_key() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine(EngineConfig { push_to_talk: Some("F20".into()), ..Default::default() });
        f.input_serial.store(77, Ordering::SeqCst);
        e.set_input_device_scoped(91, Some("fake-choice".into()));
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::InputDeviceApplied { request: 91, result: Ok(Some(route)), .. } => {
                    assert_eq!(route, DeviceRoute { id: "fake-choice".into(), serial: 77, instance: 7 });
                    break;
                }
                EngineEvent::InputCaptureOpened(_) => panic!("selection opened capture"),
                _ => {}
            }
        }
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
        let context = proof_context(23);
        authorize_proof(&e, context);
        settle();
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
        ptt::set_key("F20", true);
        let first = next_opened(&events);
        assert_eq!(first.context, context);
        assert_eq!(first.route, DeviceRoute { id: "fake-choice".into(), serial: 77, instance: 7 });
        assert!(e.input_capture_is_current(&first));
        for field in 0..11 {
            let mut wrong = first.clone();
            match field {
                0 => wrong.context.setup += 1,
                1 => wrong.context.settings_revision += 1,
                2 => wrong.context.capture_revision += 1,
                3 => wrong.permission_generation += 1,
                4 => wrong.key_epoch += 1,
                5 => wrong.route.serial += 1,
                6 => wrong.route.instance += 1,
                7 => wrong.route.id.push('x'),
                8 => wrong.context.call.owner += 1,
                9 => wrong.context.call.epoch += 1,
                _ => wrong.context.call.generation += 1,
            }
            assert!(!e.input_capture_is_current(&wrong));
        }
        pending_frame(&f, 0);
        ptt::set_key("F20", false);
        assert!(!e.input_capture_is_current(&first));
        wait_for(|| f.closes.load(Ordering::SeqCst) == 1 && f.queue.load(Ordering::SeqCst) == 0);
        loop {
            if let EngineEvent::InputCaptureClosed(proof) = events.recv_timeout(Duration::from_secs(5)).unwrap() {
                assert_eq!(proof, first); break;
            }
        }
        ptt::set_key("F20", true);
        let second = next_opened(&events);
        assert_ne!(second.key_epoch, first.key_epoch);
        assert!(!e.input_capture_is_current(&first) && e.input_capture_is_current(&second));
        f.input_actual_serial.store(78, Ordering::SeqCst);
        wait_for(|| !e.input_capture_is_current(&second) && f.closes.load(Ordering::SeqCst) == 2);
        loop {
            if let EngineEvent::InputCaptureFault { context: origin, .. } = events.recv_timeout(Duration::from_secs(5)).unwrap() {
                assert_eq!(origin, context); break;
            }
        }
        assert_eq!(f.queue.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w27_input_open_mismatch_failure_and_late_release_never_publish() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        for case in 0..3 {
            let (e, f, events) = engine(EngineConfig { input: Some("fake-choice".into()),
                push_to_talk: Some("F20".into()), ..Default::default() });
            f.input_serial.store(77, Ordering::SeqCst);
            match case {
                0 => f.input_actual_serial.store(78, Ordering::SeqCst),
                1 => f.input_failure.store(true, Ordering::SeqCst),
                _ => f.block_input_open.store(true, Ordering::SeqCst),
            }
            let context = proof_context(31 + case);
            authorize_proof(&e, context);
            ptt::set_key("F20", true);
            if case == 2 {
                wait_for(|| f.input_open_entered.load(Ordering::SeqCst));
                ptt::set_key("F20", false);
                f.release_input_open.store(true, Ordering::SeqCst);
                wait_for(|| f.closes.load(Ordering::SeqCst) == 1);
                e.revoke_microphone();
            } else {
                loop {
                    match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                        EngineEvent::InputCaptureOpened(_) => panic!("bad route opened"),
                        EngineEvent::InputCaptureFault { context: origin, .. } => { assert_eq!(origin, context); break; }
                        _ => {}
                    }
                }
            }
            settle();
            assert!(!events.try_iter().any(|event| matches!(event, EngineEvent::InputCaptureOpened(_))));
            assert_eq!(f.writes.load(Ordering::SeqCst), 0);
            assert_eq!(f.queue.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn failed_engine_reports_before_blocked_candidate_reap() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let context = proof_context(531);
        let call = context.call;
        let (old, f, events) = engine_bound(EngineConfig::default(), Some(call));
        let old = Arc::new(old);
        wait_for(|| w17_active(&old) == Some(0));
        let member = ReceiveMember { who: 42, revision: 1, ssrc: 7, gain: 1.0, muted: false };
        assert!(old.set_receive_members(call, vec![member]));
        f.input_serial.store(77, Ordering::SeqCst);
        authorize_proof(&old, context);
        let proof = next_opened(&events);
        pending_frame(&f, 0); // actual encoder -> fake transport's staged queue
        let (entered, dropping) = mpsc::channel();
        let (release, held) = mpsc::channel();
        *f.candidate_drop.lock().unwrap() = Some((entered, held));
        old.set_output_device_scoped(531, Some("blocked-candidate".into()));
        dropping.recv_timeout(Duration::from_secs(5)).expect("candidate is blocked in Drop");

        // A public mute purges the held media; that transport failure is final.
        // Do not let a broken barrier hang the test or release the candidate early.
        f.refuse_purge.store(true, Ordering::SeqCst);
        let (done, muted) = mpsc::channel();
        let muter = {
            let old = Arc::clone(&old);
            std::thread::spawn(move || { old.set_muted(true); let _ = done.send(()); })
        };
        loop {
            match events.recv_timeout(Duration::from_secs(5)).expect("Failed before candidate reap") {
                EngineEvent::Failed(reason) => { assert_eq!(reason, "fake purge failure"); break; }
                EngineEvent::OutputDeviceApplied { request: 531, .. } => panic!("uncommitted result escaped"),
                _ => {}
            }
        }
        muted.recv_timeout(Duration::from_secs(5)).expect("committed capture/transport barrier");
        muter.join().unwrap();
        assert!(!old.thread.as_ref().unwrap().is_finished(), "physical reap is still pending");
        assert!(f.closed.load(Ordering::SeqCst));
        assert_eq!((f.queue.load(Ordering::SeqCst), f.wire.load(Ordering::SeqCst)), (0, 0));
        assert!(!old.input_capture_is_current(&proof));
        assert!(!old.grant_microphone_with_preference(context, None));
        assert!(!old.set_receive_members(call, vec![member]));
        assert!(old.with_active_output(|_, _| ()).is_none());
        assert!(!f.output_lives.lock().unwrap()[0].load(Ordering::Acquire));
        assert_eq!(w17_sample_output(&f, 0), [0.0; FRAME]);
        assert_eq!(w17_sample_output(&f, 1), [0.0; FRAME]);
        // Exercise a genuinely live replacement while the old handle is still joining.
        let next = ptt::PadCall { generation: call.generation + 1, ..call };
        let (new, fresh, fresh_events) = engine_bound(EngineConfig::default(), Some(next));
        fresh.input_serial.store(88, Ordering::SeqCst);
        authorize_proof(&new, InputCaptureContext { call: next, ..context });
        let new_proof = next_opened(&fresh_events);
        assert!(new.input_capture_is_current(&new_proof));
        assert!(new.set_receive_members(next, vec![member]));
        let key_epoch = ptt::pad_generation();
        assert!(ptt::publish_pad(key_epoch, next, "PadL3", true));
        pending_frame(&fresh, 0); // new media progresses before releasing old Drop

        release.send(()).unwrap();
        drop(old); // joins the original worker; all its events are now observable
        assert!(!events.try_iter().any(|e| matches!(e, EngineEvent::Failed(_) |
            EngineEvent::OutputDeviceApplied { request: 531, .. })));
        assert!(new.input_capture_is_current(&new_proof));
        assert!(ptt::is_down("PadL3"));
        assert_eq!(ptt::pad_generation(), key_epoch);
        fresh.hold.store(false, Ordering::SeqCst);
        wait_for(|| fresh.wire.load(Ordering::SeqCst) > 0);
        assert!(!fresh.closed.load(Ordering::SeqCst));
    }

    #[test]
    fn w52_blocked_input_open_does_not_freeze_transport_mute_or_leave() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine(EngineConfig {
            push_to_talk: Some("F20".into()), ..Default::default()
        });
        f.input_serial.store(77, Ordering::SeqCst);
        f.block_input_open.store(true, Ordering::SeqCst);
        f.precommit_pcm.store(true, Ordering::SeqCst);
        let context = proof_context(520);
        authorize_proof(&e, context);
        ptt::set_key("F20", true);
        wait_for(|| f.input_open_entered.load(Ordering::SeqCst));
        let steps = f.steps.load(Ordering::SeqCst);
        wait_for(|| f.steps.load(Ordering::SeqCst) > steps + 2);
        assert_eq!(f.input_inflight.load(Ordering::SeqCst), 1,
            "the fake opener must still be blocked while transport advances");
        let old_epoch = ptt::with_key(Some("F20"), |key| key.epoch);
        ptt::set_key("F20", false);
        e.set_muted(true); // barrier must not wait for this unopened candidate
        assert_eq!(f.input_inflight.load(Ordering::SeqCst), 1);
        assert_eq!((f.queue.load(Ordering::SeqCst), f.wire.load(Ordering::SeqCst)), (0, 0));
        e.set_muted(false);
        ptt::set_key("F20", true);
        e.barrier();
        assert_eq!(f.opens.load(Ordering::SeqCst), 1, "never start second while old open is pending");
        f.release_input_open.store(true, Ordering::SeqCst);
        let fresh = next_opened(&events);
        assert_eq!(fresh.context, context);
        assert_ne!(fresh.key_epoch, old_epoch);
        assert!(e.input_capture_is_current(&fresh));
        assert_eq!(f.input_peak.load(Ordering::SeqCst), 1);
        assert_eq!(f.closes.load(Ordering::SeqCst), 1, "late native success disposed");
        e.barrier();
        assert_eq!(f.writes.load(Ordering::SeqCst), 0, "startup frame was never admitted");
        inject(&f, 0); // old callback, including after replacement
        e.barrier();
        assert_eq!(f.writes.load(Ordering::SeqCst), 0);
        pending_frame(&f, 1);
        e.revoke_microphone();
        assert!(!e.input_capture_is_current(&fresh));
        assert_eq!(f.queue.load(Ordering::SeqCst), 0);
        drop(e);

        let (e, f, events) = engine(EngineConfig {
            push_to_talk: Some("F20".into()), ..Default::default()
        });
        f.input_serial.store(77, Ordering::SeqCst);
        f.block_input_open.store(true, Ordering::SeqCst);
        f.precommit_pcm.store(true, Ordering::SeqCst);
        authorize_proof(&e, proof_context(521));
        ptt::set_key("F20", true);
        wait_for(|| f.input_open_entered.load(Ordering::SeqCst));
        e.set_transmit(false);
        assert_eq!(f.input_inflight.load(Ordering::SeqCst), 1);
        e.retire_call();
        wait_for(|| f.closed.load(Ordering::SeqCst));
        assert_eq!(f.input_inflight.load(Ordering::SeqCst), 1,
            "retire transport before waiting for old candidate teardown");
        f.release_input_open.store(true, Ordering::SeqCst);
        drop(e);
        assert_eq!(f.input_inflight.load(Ordering::SeqCst), 0);
        assert_eq!(f.closes.load(Ordering::SeqCst), 1);
        assert_eq!(f.opens.load(Ordering::SeqCst), 1);
        assert!(!events.try_iter().any(|event| matches!(event, EngineEvent::InputCaptureOpened(_))));
        assert_eq!(f.writes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w52_input_graph_read_leaves_media_and_selection_control_responsive() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine(EngineConfig::default());
        f.input_serial.store(77, Ordering::SeqCst);
        f.block_input_resolve.store(true, Ordering::SeqCst);
        e.set_input_device_scoped(701, Some("old-choice".into()));
        wait_for(|| f.resolve_entered.load(Ordering::SeqCst));
        e.set_muted(true);
        e.set_input_device_scoped(702, Some("new-choice".into()));
        assert_eq!(f.resolve_inflight.load(Ordering::SeqCst), 1);
        let steps = f.steps.load(Ordering::SeqCst);
        wait_for(|| f.steps.load(Ordering::SeqCst) > steps + 2);
        f.release_input_resolve.store(true, Ordering::SeqCst);
        let mut superseded = false;
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::InputDeviceApplied { request: 701, result: Err(_), .. } => superseded = true,
                EngineEvent::InputDeviceApplied { request: 701, result: Ok(_), .. } => panic!("stale selection applied"),
                EngineEvent::InputDeviceApplied { request: 702, result: Ok(Some(route)), .. } => {
                    assert_eq!(route.id, "new-choice");
                    break;
                }
                EngineEvent::InputCaptureOpened(_) => panic!("selection must not open input"),
                _ => {}
            }
        }
        assert!(superseded);
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w52_input_selection_supersedes_blocked_open_without_granting_capture() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine(EngineConfig::default());
        f.input_serial.store(77, Ordering::SeqCst);
        f.block_input_open.store(true, Ordering::SeqCst);
        authorize_proof(&e, proof_context(522));
        wait_for(|| f.input_open_entered.load(Ordering::SeqCst));
        e.set_input_device_scoped(601, Some("old-choice".into()));
        e.set_input_device_scoped(602, Some("new-choice".into()));
        assert_eq!(f.input_inflight.load(Ordering::SeqCst), 1);
        let steps = f.steps.load(Ordering::SeqCst);
        wait_for(|| f.steps.load(Ordering::SeqCst) > steps + 2);
        f.release_input_open.store(true, Ordering::SeqCst);
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::InputDeviceApplied { request: 602, result: Ok(Some(route)), .. } => {
                    assert_eq!(route.id, "new-choice");
                    break;
                }
                EngineEvent::InputCaptureOpened(_) => panic!("retired permission published a proof"),
                _ => {}
            }
        }
        e.barrier();
        assert_eq!(f.opens.load(Ordering::SeqCst), 1);
        assert_eq!(f.closes.load(Ordering::SeqCst), 1);
        assert_eq!(f.writes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w43_stale_open_failure_cannot_revoke_new_ptt_on_same_route() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        for repress_before_error in [false, true] {
            let (e, f, events) = engine(EngineConfig {
                push_to_talk: Some("F20".into()), ..Default::default()
            });
            f.input_serial.store(77, Ordering::SeqCst);
            f.block_input_open.store(true, Ordering::SeqCst);
            f.fail_released_input_open_once.store(true, Ordering::SeqCst);
            let context = proof_context(43);
            authorize_proof(&e, context);
            ptt::set_key("F20", true);
            wait_for(|| f.input_open_entered.load(Ordering::SeqCst));
            let old_epoch = ptt::with_key(Some("F20"), |key| key.epoch);
            ptt::set_key("F20", false);
            if repress_before_error { ptt::set_key("F20", true); }
            f.release_input_open.store(true, Ordering::SeqCst);
            if !repress_before_error {
                e.barrier();
                assert_eq!(f.opens.load(Ordering::SeqCst), 1, "no reopen on release");
                ptt::set_key("F20", true);
            }
            let fresh = next_opened(&events);
            assert_eq!(fresh.context, context);
            assert_eq!(fresh.route.serial, 77);
            assert_ne!(fresh.key_epoch, old_epoch);
            assert!(e.input_capture_is_current(&fresh));
            assert_eq!(f.opens.load(Ordering::SeqCst), 2);
            assert_eq!(f.callbacks.lock().unwrap().len(), 1, "only the new pipe can deliver");
            assert_eq!(f.writes.load(Ordering::SeqCst), 0);
            pending_frame(&f, 0);
            e.revoke_microphone();
            assert!(!e.input_capture_is_current(&fresh));
            assert_eq!(f.queue.load(Ordering::SeqCst), 0);
            assert_eq!(f.wire.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn w43_stale_open_failure_rechecks_pin_before_a_replacement_can_open() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine(EngineConfig {
            push_to_talk: Some("F20".into()), ..Default::default()
        });
        f.input_serial.store(77, Ordering::SeqCst);
        f.block_input_open.store(true, Ordering::SeqCst);
        f.fail_released_input_open_once.store(true, Ordering::SeqCst);
        let context = proof_context(44);
        authorize_proof(&e, context);
        ptt::set_key("F20", true);
        wait_for(|| f.input_open_entered.load(Ordering::SeqCst));
        ptt::set_key("F20", false);
        f.input_serial.store(78, Ordering::SeqCst); // same name, new service object
        ptt::set_key("F20", true);
        f.release_input_open.store(true, Ordering::SeqCst);
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::InputCaptureOpened(_) => panic!("replacement inherited old consent"),
                EngineEvent::InputCaptureFault { context: origin, reason } => {
                    assert_eq!(origin, context);
                    assert_eq!(reason, "The microphone route changed; select and authorize it again");
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(f.opens.load(Ordering::SeqCst), 1);
        assert!(f.callbacks.lock().unwrap().is_empty());
        assert_eq!(f.writes.load(Ordering::SeqCst), 0);
        assert_eq!(f.wire.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w52_voice_ptt_wake_fault_on_release_repress_retires_the_same_grant() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        for crossed_mute in [false, true] {
            let context = proof_context(52);
            let (e, f, events) = engine_bound(
                EngineConfig { push_to_talk: Some("F20".into()), ..Default::default() },
                Some(context.call),
            );
            f.input_serial.store(77, Ordering::SeqCst);
            authorize_proof(&e, context);
            ptt::set_key("F20", true);
            let old = next_opened(&events);
            let old_stamp = e.shared.with_talking_generation(|stamp, _, _| stamp).unwrap();
            assert!(old_stamp.capture_live);
            pending_frame(&f, 0);

            // Model PipeWire observing a PCM wake gap with the same endpoint
            // identity still resolvable. Both fresh key edges reach the worker
            // before it can check or discard the old Capture.
            let resume = pause_voice_worker(&f);
            f.input_lives.lock().unwrap()[0].store(false, Ordering::SeqCst);
            ptt::set_key("F20", false);
            ptt::set_key("F20", true);
            if crossed_mute {
                // Cross both physical key edges with the synchronous mute barrier
                // while the old stream is still owned by the worker.
                std::thread::scope(|scope| {
                    let muted = scope.spawn(|| e.set_muted(true));
                    wait_for(|| e.shared.gate.lock().unwrap().muted);
                    resume.send(()).unwrap();
                    muted.join().unwrap();
                });
            } else {
                resume.send(()).unwrap();
            }
            let mut closed = false;
            loop {
                match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                    EngineEvent::InputCaptureOpened(_) => panic!("repress reopened a failed microphone under the old grant"),
                    EngineEvent::InputCaptureClosed(proof) => {
                        assert_eq!(proof, old);
                        closed = true;
                    }
                    EngineEvent::InputCaptureFault { context: origin, .. } => {
                        assert_eq!(origin, context);
                        break;
                    }
                    _ => {}
                }
            }
            assert!(closed);
            assert_eq!(f.opens.load(Ordering::SeqCst), 1);
            assert_eq!(f.closes.load(Ordering::SeqCst), 1);
            assert_eq!(f.queue.load(Ordering::SeqCst), 0);
            assert!(f.purges.load(Ordering::SeqCst) > 0);
            assert!(!e.input_capture_is_current(&old));
            assert_eq!(e.with_current_talking(context.call, old_stamp, |_| ()), None);

            // Neither quick mute/unmute nor another press grants the microphone.
            e.set_muted(true);
            e.set_muted(false);
            ptt::set_key("F20", false);
            ptt::set_key("F20", true);
            e.barrier();
            assert_eq!(f.opens.load(Ordering::SeqCst), 1);

            // Re-select and explicitly grant a different endpoint. A held key
            // must not inherit the old permit; the first fresh press must work.
            f.input_serial.store(78, Ordering::SeqCst);
            e.set_input_device_scoped(152, Some("replacement-mic".into()));
            let renewed = InputCaptureContext { capture_revision: 53, ..context };
            authorize_proof(&e, renewed);
            e.barrier();
            assert_eq!(f.opens.load(Ordering::SeqCst), 1);
            ptt::set_key("F20", false);
            ptt::set_key("F20", true);
            let fresh = next_opened(&events);
            assert_eq!(fresh.context, renewed);
            assert_eq!(fresh.route.id, "replacement-mic");
            assert_eq!(fresh.route.serial, 78);
            assert_ne!(fresh.key_epoch, old.key_epoch);
            assert!(e.input_capture_is_current(&fresh));
            f.hold.store(false, Ordering::SeqCst);
            inject(&f, 0);
            e.barrier();
            assert_eq!(f.wire.load(Ordering::SeqCst), 0, "old callback cannot use a new grant");
            inject(&f, 1);
            wait_for(|| f.wire.load(Ordering::SeqCst) == 1);
        }
    }

    #[test]
    fn w52_voice_ptt_wake_old_pipe_fault_cannot_clear_an_already_renewed_grant() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let old_context = proof_context(54);
        let (e, f, events) = engine(EngineConfig {
            push_to_talk: Some("F20".into()), ..Default::default()
        });
        f.input_serial.store(77, Ordering::SeqCst);
        authorize_proof(&e, old_context);
        ptt::set_key("F20", true);
        let old = next_opened(&events);
        pending_frame(&f, 0);

        let resume = pause_voice_worker(&f);
        f.input_lives.lock().unwrap()[0].store(false, Ordering::SeqCst);
        let new_context = InputCaptureContext { capture_revision: 55, ..old_context };
        authorize_proof(&e, new_context);
        ptt::set_key("F20", false);
        ptt::set_key("F20", true);
        resume.send(()).unwrap();

        let fresh = next_opened(&events);
        assert_eq!(fresh.context, new_context);
        assert_eq!(fresh.route, old.route);
        assert_ne!(fresh.permission_generation, old.permission_generation);
        assert!(!e.input_capture_is_current(&old));
        assert!(e.input_capture_is_current(&fresh));
        assert_eq!(f.queue.load(Ordering::SeqCst), 0);
        f.hold.store(false, Ordering::SeqCst);
        inject(&f, 1);
        wait_for(|| f.wire.load(Ordering::SeqCst) == 1);
    }


    #[test]
    fn w52_processing_readback_requires_exact_worker_and_latest_installed_request() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, fake, _) = engine(EngineConfig { muted: true, ..Default::default() });
        let desired = InputProcessingConfig { noise_gate: crate::NoiseGateLevel::High, auto_gain_control: true };
        let request = |engine: &Engine, cfg| {
            let (tx, rx) = mpsc::channel();
            assert!(engine.set_input_processing_tracked(cfg, move |proof| { let _ = tx.send(proof); }));
            rx.recv_timeout(Duration::from_secs(2)).expect("fake worker did not acknowledge")
        };
        let old = request(&e, desired);
        assert_eq!(old.current_for(&e), Some(desired));
        let current = request(&e, desired); // equal value, fresh request
        assert_eq!(old.current_for(&e), None);
        assert_eq!(current.current_for(&e), Some(desired));
        assert_eq!(fake.opens.load(Ordering::SeqCst), 0);
        e.retire_call();
        assert_eq!(current.current_for(&e), None);
        let (replacement, newer, _) = engine(EngineConfig { muted: true, ..Default::default() });
        assert_eq!(current.current_for(&replacement), None);
        let next = request(&replacement, InputProcessingConfig::default());
        assert_eq!(next.current_for(&replacement), Some(InputProcessingConfig::default()));
        assert_eq!(newer.opens.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w52_voice_processing_authority_ptt_mute_zero_and_device_edges() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, _) = engine(EngineConfig { push_to_talk: Some("F20".into()), ..Default::default() });
        let on = InputProcessingConfig { noise_gate: crate::NoiseGateLevel::Medium, auto_gain_control: true };
        e.set_input_processing(on);
        e.barrier();
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
        authorize(&e);
        e.barrier();
        assert_eq!(f.opens.load(Ordering::SeqCst), 0); // PTT up
        ptt::set_key("F20", true);
        wait_for(|| f.opens.load(Ordering::SeqCst) == 1);
        pending_frame(&f, 0); // private, already encoded, not sent by the fixture
        e.set_input_gain(0.0);
        assert_eq!(f.queue.load(Ordering::SeqCst), 0);
        assert_eq!(f.opens.load(Ordering::SeqCst), 1); // fader is not a new device or grant
        pending_frame(&f, 0); // approved silence still follows the normal packet path
        e.set_input_gain(0.5);
        e.barrier();
        assert_eq!(f.queue.load(Ordering::SeqCst), 0);
        e.set_muted(true);
        e.set_input_processing(on);
        e.barrier();
        assert_eq!(f.closes.load(Ordering::SeqCst), 1);
        let writes = f.writes.load(Ordering::SeqCst);
        inject(&f, 0); settle();
        assert_eq!(f.writes.load(Ordering::SeqCst), writes);
        e.set_input_device(Some("fixture-next-input".into()));
        e.set_muted(false);
        ptt::set_key("F20", true);
        e.barrier();
        assert_eq!(f.opens.load(Ordering::SeqCst), 1);
        assert_eq!(f.wire.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w52_voice_processing_gate_closed_keeps_rtp_clock_and_clears_stale_gain() {
        let mut transport = FakeTransport(Arc::new(FakeState::default()));
        let mut sender = AudioSender::new(1.0, transport.ssrc());
        let cfg = InputProcessingConfig { noise_gate: crate::NoiseGateLevel::Medium, auto_gain_control: true };
        sender.set_processing(cfg);
        sender.begin().unwrap();
        let quiet = CapturedFrame { captured_at: PcmTime::now(), pcm: [0.001; FRAME] };
        let mut seq = sender.seq;
        let mut prev = None;
        for _ in 0..30 {
            sender.frame(&quiet, &mut transport).unwrap();
            seq += 1;
            assert_eq!(sender.seq, seq);
            let current = sender.last_samples.unwrap();
            if let Some(last) = prev { assert!(current >= last + FRAME as u64); }
            prev = Some(current);
        }
        assert_eq!(transport.0.writes.load(Ordering::SeqCst), 30);
        assert!(!sender.talking_at(PcmTime::now()));
        let probe = [0.031; FRAME];
        let mut fresh = InputProcessor::default(); fresh.configure(cfg);
        let mut expected = probe; fresh.process(&mut expected, 1.0);
        for _ in 0..50 { let mut warm = probe; sender.processing.process(&mut warm, 1.0); }
        sender.clear(); sender.begin().unwrap();
        let mut reset = probe; sender.processing.process(&mut reset, 1.0);
        assert_eq!(reset, expected);
        assert_eq!(sender.seq, seq);
        assert_eq!(sender.last_samples, prev);
    }

    #[test]
    fn w52_voice_ptt_wake_talking_expires_without_new_pcm() {
        let mut transport = FakeTransport(Arc::new(FakeState::default()));
        let mut sender = AudioSender::new(1.0, transport.ssrc());
        sender.begin().unwrap();
        let start = PcmTime::now();
        let at = |delta| PcmTime { monotonic: start.monotonic + delta, wall: start.wall + delta };
        let pcm = synthetic_speech(7).try_into().expect("one fixture frame");
        let speech = CapturedFrame { captured_at: start, pcm };
        sender.frame(&speech, &mut transport).unwrap();
        assert!(sender.talking_at(start));
        let quiet = CapturedFrame { captured_at: at(Duration::from_millis(20)), pcm: [0.0; FRAME] };
        sender.frame(&quiet, &mut transport).unwrap();
        assert!(sender.talking_at(at(TALKING_HOLD - Duration::from_millis(1))));
        assert!(!sender.talking_at(at(TALKING_HOLD)));
        assert!(!sender.talking_at(PcmTime { monotonic: start.monotonic, wall: start.wall + TALKING_HOLD }));
        sender.clear();
        assert!(!sender.talking_at(start));
    }

    #[test]
    fn w36_capture_stale_proof_and_staged_packet_fail_closed_then_rejoin_revalidates() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (peer, receiver, _) = engine(EngineConfig::default());
        peer.set_speakers(vec![99]);
        wait_for(|| w17_active(&peer) == Some(0));
        let (e, f, events) = engine(EngineConfig { push_to_talk: Some("F20".into()), ..Default::default() });
        *f.ring.lock().unwrap() = Some(FakeRing { peer: Arc::downgrade(&receiver), packets: Default::default() });
        f.input_serial.store(77, Ordering::SeqCst);
        authorize_proof(&e, proof_context(24));
        ptt::set_key("F20", true);
        let first = next_opened(&events);
        assert!(e.input_capture_is_current(&first));
        {
            // Freeze the worker: no Closed/Fault event can rescue a cached
            // readback. The observed native replacement alone must revoke it.
            let gate = e.shared.gate.lock().unwrap();
            f.input_actual_serial.store(78, Ordering::SeqCst);
            assert!(!gate.live_capture.as_ref().unwrap().confirms(&first));
            f.input_actual_serial.store(0, Ordering::SeqCst);
        }
        // Fake transport observes the route changing *after* encoding and
        // staging the packet but before the first possible network step.
        f.replace_input_on_enqueue.store(78, Ordering::SeqCst);
        inject(&f, 0);
        wait_for(|| f.closes.load(Ordering::SeqCst) == 1 && f.purges.load(Ordering::SeqCst) != 0);
        assert!(!e.input_capture_is_current(&first));
        assert_eq!(f.writes.load(Ordering::SeqCst), 1);
        assert_eq!(f.queue.load(Ordering::SeqCst), 0);
        assert_eq!(f.wire.load(Ordering::SeqCst), 0);
        assert_eq!(w17_sample_output(&receiver, 0), [0.0; FRAME]);

        // New consent is not permission to adopt a same-name replacement.
        f.input_serial.store(78, Ordering::SeqCst);
        f.input_actual_serial.store(0, Ordering::SeqCst);
        let renewed = proof_context(25);
        authorize_proof(&e, renewed);
        loop {
            if let EngineEvent::InputCaptureFault { context, .. } = events.recv_timeout(Duration::from_secs(5)).unwrap() {
                if context == renewed { break; }
            }
        }
        assert_eq!(f.opens.load(Ordering::SeqCst), 1);
        e.set_input_device_scoped(120, None);
        authorize_proof(&e, proof_context(26));
        ptt::set_key("F20", true);
        let fresh = next_opened(&events);
        assert_eq!(fresh.route.serial, 78);
        assert!(!e.input_capture_is_current(&first) && e.input_capture_is_current(&fresh));
        inject(&f, 0);
        assert_eq!(f.wire.load(Ordering::SeqCst), 0);
        for _ in 0..8 { inject(&f, 1); }
        wait_for(|| rms(&w17_sample_output(&receiver, 0)) > 0.001);
        assert_eq!(receiver.opens.load(Ordering::SeqCst), 0);
        pending_frame(&f, 1);
        e.set_muted(true);
        let sent = f.wire.load(Ordering::SeqCst);
        f.hold.store(false, Ordering::SeqCst);
        inject(&f, 1);
        e.retire_call();
        (f.callbacks.lock().unwrap()[1])(&[0.25; FRAME]);
        assert!(!e.input_capture_is_current(&fresh));
        assert_eq!(f.wire.load(Ordering::SeqCst), sent);
        assert_eq!(f.queue.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn voice_v7_no_capture_from_default_config_join_unmute_or_device() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,_)=engine(EngineConfig{muted:false,..Default::default()});
        e.set_input_device(Some("fake-choice".into()));e.set_transmit(true);e.set_muted(false);
        settle();assert_eq!(f.opens.load(Ordering::SeqCst),0);
        assert_eq!(f.wire.load(Ordering::SeqCst),0);
        e.grant_microphone();
        wait_for(||f.opens.load(Ordering::SeqCst)==1);
        pending_frame(&f, 0); // prove active capture, not just attempted entry
        e.set_muted(true);
        assert_eq!(f.closes.load(Ordering::SeqCst),1);
        drop(e);
    }

    #[test]
    fn voice_v7_mute_revoke_reopen_and_stale_pcm() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,_)=engine(EngineConfig::default());
        authorize(&e);wait_for(||f.opens.load(Ordering::SeqCst)==1);
        pending_frame(&f,0);e.set_muted(true);
        assert_eq!(f.closes.load(Ordering::SeqCst),1);
        assert_eq!(f.queue.load(Ordering::SeqCst),0);
        assert!(f.purges.load(Ordering::SeqCst)>0);
        f.hold.store(false,Ordering::SeqCst);inject(&f,0);settle();
        assert_eq!(f.wire.load(Ordering::SeqCst),0);
        e.set_muted(false);wait_for(||f.opens.load(Ordering::SeqCst)==2);
        let before=f.writes.load(Ordering::SeqCst);
        inject(&f,0);settle();assert_eq!(f.writes.load(Ordering::SeqCst),before);
        pending_frame(&f,1);e.revoke_microphone();
        assert_eq!(f.closes.load(Ordering::SeqCst),2);
        assert_eq!(f.queue.load(Ordering::SeqCst),0);
        e.set_muted(false);e.set_transmit(true);settle();
        assert_eq!(f.opens.load(Ordering::SeqCst),2);
        drop(e);
    }

    #[test]
    fn w12_physical_pad_never_grants_capture_and_cuts_buffered_permits(){
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let key="PadR3";
        let call=ptt::PadCall{owner:17,epoch:8,generation:2,target:ptt::PadTarget::Friend(42)};
        let other=ptt::PadCall{generation:3,..call};
        let (e,f,_)=engine(EngineConfig { push_to_talk:Some(key.into()), ..Default::default() });
        assert!(ptt::publish_pad(ptt::pad_generation(),call,key,true));
        settle(); assert_eq!(f.opens.load(Ordering::SeqCst),0);
        authorize(&e);
        assert!(ptt::publish_pad(ptt::pad_generation(),call,key,true));
        settle(); assert_eq!(f.opens.load(Ordering::SeqCst),0); // generic grant not a pad scope
        e.grant_microphone_scoped(call);
        let epoch=ptt::pad_generation();
        assert!(ptt::publish_pad(epoch,other,key,true));
        settle(); assert_eq!(f.opens.load(Ordering::SeqCst),0); // stale generation/target
        ptt::set_key(key,true); // keyboard adapter cannot author a pad press
        settle(); assert_eq!(f.opens.load(Ordering::SeqCst),0);
        assert!(ptt::publish_pad(epoch,call,key,true)); wait_for(||f.opens.load(Ordering::SeqCst)==1);
        pending_frame(&f,0); ptt::retire_pad(); assert!(!ptt::publish_pad(epoch,call,key,true));
        wait_for(||f.closes.load(Ordering::SeqCst)>=1 && f.queue.load(Ordering::SeqCst)==0);
        f.hold.store(false,Ordering::SeqCst); inject(&f,0); settle();
        assert_eq!(f.wire.load(Ordering::SeqCst),0);
    }

    #[test]
    fn voice_v7_ptt_release_reset_and_rapid_repress_discard_old_epoch() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,_)=engine(EngineConfig{push_to_talk:Some("F20".into()),..Default::default()});
        authorize(&e);settle();assert_eq!(f.opens.load(Ordering::SeqCst),0);
        ptt::set_key("F20",true);wait_for(||f.opens.load(Ordering::SeqCst)==1);
        pending_frame(&f,0);ptt::set_key("F20",false);ptt::set_key("F20",true);
        wait_for(||f.closes.load(Ordering::SeqCst)>=1 && f.opens.load(Ordering::SeqCst)>=2);
        assert_eq!(f.queue.load(Ordering::SeqCst),0);
        f.hold.store(false,Ordering::SeqCst);
        inject(&f,0);settle();assert_eq!(f.wire.load(Ordering::SeqCst),0);
        ptt::reset();wait_for(||f.closes.load(Ordering::SeqCst)>=2);
        e.set_push_to_talk(Some("bad saved key".into()));settle();
        assert_eq!(f.opens.load(Ordering::SeqCst),2);
        drop(e);
    }

    #[test]
    fn voice_v7_lost_back_device_failure_and_discard_error_are_fail_closed() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,_)=engine(EngineConfig::default());
        authorize(&e);wait_for(||f.opens.load(Ordering::SeqCst)==1);pending_frame(&f,0);
        f.events.lock().unwrap().push(LinkEvent::Lost);
        wait_for(||f.closes.load(Ordering::SeqCst)==1);
        f.events.lock().unwrap().push(LinkEvent::Back);
        e.set_input_device(Some("new fake input".into()));settle();
        assert_eq!(f.opens.load(Ordering::SeqCst),1);
        authorize(&e);wait_for(||f.opens.load(Ordering::SeqCst)==2);
        pending_frame(&f,1);
        f.refuse_purge.store(true,Ordering::SeqCst);
        e.set_muted(true);
        assert!(f.closed.load(Ordering::SeqCst));
        assert_eq!(f.wire.load(Ordering::SeqCst),0);
        drop(e);

        let (e,f,events)=engine(EngineConfig::default());
        f.input_failure.store(true,Ordering::SeqCst);authorize(&e);
        while !matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(),EngineEvent::NoMic(_)) {}
        e.set_input_device(Some("replacement".into()));settle();
        assert_eq!(f.opens.load(Ordering::SeqCst),1);
        assert_eq!(f.writes.load(Ordering::SeqCst),0);
        drop(e);
    }

    #[test]
    fn w15_ordered_loss_and_back_without_opening_microphone() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,events)=engine(EngineConfig::default());
        f.events.lock().unwrap().extend([LinkEvent::Back,LinkEvent::Lost,LinkEvent::Lost,LinkEvent::Back,LinkEvent::Back]);
        assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap(),EngineEvent::MediaLost);
        assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap(),EngineEvent::MediaBack);
        e.set_transmit(true); e.set_muted(false); settle();
        assert_eq!(f.opens.load(Ordering::SeqCst),0);
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn w15_input_switch_purges_before_receipt_and_denies_old_callbacks() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,events)=engine(EngineConfig::default());
        authorize(&e);
        wait_for(|| f.opens.load(Ordering::SeqCst)==1);
        pending_frame(&f,0);
        e.set_input_device_scoped(42,Some("replacement".into()));
        assert_eq!(f.closes.load(Ordering::SeqCst),1);
        assert_eq!(f.queue.load(Ordering::SeqCst),0);
        loop {
            if let EngineEvent::InputDeviceApplied { request, selection, result }=events.recv_timeout(Duration::from_secs(5)).unwrap() {
                assert_eq!((request,selection,result),(42,Some("replacement".into()),Ok(None)));
                break;
            }
        }
        f.hold.store(false,Ordering::SeqCst);
        e.set_transmit(true); e.set_muted(false);
        inject(&f,0); settle();
        assert_eq!(f.opens.load(Ordering::SeqCst),1);
        assert_eq!(f.wire.load(Ordering::SeqCst),0);
        authorize(&e);
        wait_for(|| f.opens.load(Ordering::SeqCst)==2);
    }

    #[test]
    fn w15_same_name_replacement_between_ptt_presses_needs_selection_and_grant() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,events)=engine(EngineConfig{input:Some("fake-choice".into()),push_to_talk:Some("F20".into()),..Default::default()});
        f.input_serial.store(77,Ordering::SeqCst);
        authorize(&e);
        ptt::set_key("F20",true);
        wait_for(|| f.opens.load(Ordering::SeqCst)==1);
        pending_frame(&f,0);
        ptt::set_key("F20",false);
        wait_for(|| f.closes.load(Ordering::SeqCst)==1 && f.queue.load(Ordering::SeqCst)==0);
        f.input_serial.store(78,Ordering::SeqCst);
        ptt::set_key("F20",true);
        while !matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(),EngineEvent::NoMic(_)) {}
        assert_eq!(f.opens.load(Ordering::SeqCst),1);
        e.set_input_device_scoped(81,Some("fake-choice".into()));
        loop {
            if let EngineEvent::InputDeviceApplied { request, result, .. }=events.recv_timeout(Duration::from_secs(5)).unwrap() {
                assert_eq!(request,81);
                assert_eq!(result.unwrap().unwrap().serial,78);
                break;
            }
        }
        settle();
        assert_eq!(f.opens.load(Ordering::SeqCst),1);
        authorize(&e);
        ptt::set_key("F20",true);
        wait_for(|| f.opens.load(Ordering::SeqCst)==2);
        f.hold.store(false,Ordering::SeqCst);
        inject(&f,0); settle();
        assert_eq!(f.wire.load(Ordering::SeqCst),0);
    }

    fn w17_sample_output(f: &FakeState, index: usize) -> [f32; FRAME] {
        let mut buf = [1.0; FRAME];
        (f.pulls.lock().unwrap()[index])(&mut buf);
        buf
    }

    fn w17_seed_mixes(mixes: &mut [&mut Mixer]) {
        let mut enc = Encoder::new().unwrap();
        for seq in 0..8 {
            let mut packet = [0; 500];
            let n = enc.encode(&synthetic_speech(seq), &mut packet).unwrap();
            for mix in mixes.iter_mut() {
                mix.push(937, seq as u64, &packet[..n]);
            }
        }
    }

    fn w17_seed_output(e: &Engine) {
        w17_seed_mixes(&mut [&mut e.shared.receive.lock().unwrap().mix]);
    }

    fn w17_active(e: &Engine) -> Option<u64> {
        e.shared.output.lock().unwrap().active_generation()
    }

    #[test]
    fn w35_output_default_activation_loss_and_reopen_have_live_proof_not_a_settings_request() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (wake, wakes) = mpsc::channel();
        let (e, f, events) = engine_bound_observing(EngineConfig::default(), Some(proof_context(1).call),
            Some(Box::new(move || { let _ = wake.send(()); })));
        let current = || e.with_active_output(|request, route| (request, route.clone()));
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        let (request, first) = current().expect("confirmed default mixer owner");
        assert_eq!(request,None);
        assert_eq!(first.id,"fake-default-output");
        assert_ne!(first.serial,0);
        assert_ne!(first.instance,0);
        assert!(!events.try_iter().any(|event| matches!(event,EngineEvent::OutputDeviceApplied{..})));
        f.events.lock().unwrap().push(LinkEvent::Lost);
        while !matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(), EngineEvent::MediaLost) {}
        assert!(current().is_none(),"transport loss invalidates current call readback");
        f.events.lock().unwrap().push(LinkEvent::Back);
        while !matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(), EngineEvent::MediaBack) {}
        assert_eq!(current(),Some((None,first.clone())),"receive-only recovery rechecks the actual route");
        f.output_lives.lock().unwrap()[0].store(false, Ordering::Release);
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(current().is_none(),"a delayed wake cannot resurrect the old default");
        e.set_output_device_scoped(73, None);
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        let (request, second) = current().unwrap();
        assert_eq!(request, Some(73));
        assert_eq!(first.id, second.id);
        assert_ne!(first.serial, second.serial);
        loop {
            if let EngineEvent::OutputDeviceApplied {request, selection, result} = events.recv_timeout(Duration::from_secs(5)).unwrap() {
                assert_eq!((request,selection,result), (73,None,Ok(Some(second)))); break;
            }
        }
        assert_eq!(f.opens.load(Ordering::SeqCst),0);
        e.retire_call();
        assert!(current().is_none());
    }

    #[test]
    fn w52_voice_resume_output_retry_is_bounded_and_yields_to_new_choice() {
        let now = Instant::now();
        let initial = OutputRequest { generation: 3, request: Some(4), device: Some("speaker-A".into()), recovery: false };
        let mut recovery = OutputRecovery::new(&initial, now);
        let mut gate = OutputGate { latest_request: 3, ..OutputGate::default() };
        recovery.schedule(now);
        assert!(recovery.reserve(&mut gate, now + OUTPUT_RETRY_DELAYS[0]).is_none());
        gate.media_online = true;
        assert!(recovery.reserve(&mut gate, now).is_none());
        let mut fault_at = now;
        for (i, delay) in OUTPUT_RETRY_DELAYS.into_iter().enumerate() {
            let request = recovery.reserve(&mut gate, fault_at + delay).unwrap();
            assert_eq!(request.generation, 4 + i as u64);
            assert_eq!(request.request, Some(4));
            assert_eq!(request.device.as_deref(), Some("speaker-A"));
            assert!(request.recovery);
            fault_at += delay;
            recovery.schedule(fault_at);
        }
        assert!(recovery.reserve(&mut gate, fault_at + OUTPUT_RETRY_REARM).is_none());

        recovery.active_since = Some(fault_at);
        let stable_loss = fault_at + OUTPUT_RETRY_REARM;
        recovery.schedule(stable_loss);
        assert_eq!(recovery.attempts, 0);
        // A new explicit selection supersedes the old recovery even if queued.
        gate.latest_request += 1;
        assert!(recovery.reserve(&mut gate, stable_loss + OUTPUT_RETRY_DELAYS[0]).is_none());
    }

    #[test]
    fn w52_voice_resume_rebinds_only_output_without_replaying_old_pcm_or_granting_mic() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine_with_output_recovery(EngineConfig::default(), None, None, true);
        wait_for(|| w17_active(&e) == Some(0));
        e.set_output_device_scoped(77, Some("speaker-A".into()));
        let original = loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::OutputDeviceApplied { request: 77, result: Ok(Some(route)), .. } => break route,
                EngineEvent::OutputDeviceApplied { request: 77, .. } => panic!("original speaker selection failed"),
                _ => {}
            }
        };
        assert_eq!(original.id, "speaker-A");
        w17_seed_output(&e);
        authorize(&e);
        wait_for(|| f.callbacks.lock().unwrap().len() == 1);
        pending_frame(&f, 0);

        f.output_lives.lock().unwrap()[1].store(false, Ordering::Release);
        loop {
            if matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(), EngineEvent::NoSpeakers(_)) { break; }
        }
        e.revoke_microphone();
        assert_eq!(f.queue.load(Ordering::SeqCst), 0, "revocation purges staged capture");
        f.hold.store(false, Ordering::SeqCst);
        assert_eq!(w17_sample_output(&f, 1), [0.0; FRAME]);
        wait_for(|| w17_active(&e) == Some(2));
        let recovered = e.with_active_output(|request, route| (request, route.clone())).unwrap();
        assert_eq!(recovered.0, Some(77));
        assert_eq!(recovered.1.id, original.id);
        assert_ne!(recovered.1.serial, original.serial);
        assert_eq!(w17_sample_output(&f, 2), [0.0; FRAME], "old speaker PCM must not survive wake");
        assert!(!events.try_iter().any(|event| matches!(event, EngineEvent::OutputDeviceApplied { .. })));
        inject(&f, 0);
        settle();
        assert_eq!(f.opens.load(Ordering::SeqCst), 1, "output recovery never reopens the revoked mic");
        assert_eq!(f.wire.load(Ordering::SeqCst), 0, "no retired callback can send");
        e.retire_call();
        assert!(e.with_active_output(|_, _| ()).is_none());
    }

    #[test]
    fn w51_healthy_speaker_handoff_retires_old_audio_and_keeps_replay_floor() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine(EngineConfig { output: Some("speaker-A".into()), ..Default::default() });
        wait_for(|| w17_active(&e) == Some(0));
        e.set_speakers(vec![937]);
        let packet = w40_numeric_packet();
        let old_version = {
            let mut rx = e.shared.receive.lock().unwrap();
            let v = rx.version;
            for seq in 1..9 { assert!(rx.receive(v, 937, seq, &packet)); }
            v
        };
        // Leave that real synthetic decoder/queue data pending on a healthy
        // route. A new successfully confirmed endpoint must not inherit it.
        e.set_output_device_scoped(74, Some("speaker-B".into()));
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::OutputDeviceApplied { request: 74, result: Ok(Some(route)), .. } => {
                    assert_eq!(route.id, "speaker-B");
                    break;
                }
                EngineEvent::OutputDeviceApplied { request: 74, .. } => panic!("candidate failed"),
                _ => {}
            }
        }
        assert_eq!(w17_active(&e), Some(1));
        assert_eq!(w17_sample_output(&f, 0), [0.0; FRAME]);
        assert_eq!(w17_sample_output(&f, 1), [0.0; FRAME]);
        {
            let mut rx = e.shared.receive.lock().unwrap();
            let now = rx.version;
            assert_ne!(old_version, now);
            assert!(!rx.receive(old_version, 937, 9, &packet));
            // Replays under the new policy retain the same authenticated
            // sequence floor, so they cannot recreate the discarded frame.
            for seq in 1..9 { rx.receive(now, 937, seq, &packet); }
            let mut out = [1.0; FRAME];
            rx.mix.pull(&mut out);
            assert_eq!(out, [0.0; FRAME]);
            for seq in 9..17 { assert!(rx.receive(now, 937, seq, &packet)); }
        }
        wait_for(|| rms(&w17_sample_output(&f, 1)) > 0.001);
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w17_denied_candidate_keeps_audible_a_and_never_drains_its_mixer() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine(EngineConfig { output: Some("speaker-A".into()), ..Default::default() });
        wait_for(|| w17_active(&e) == Some(0));
        e.set_output_device_scoped(61, Some("denied-output".into()));
        wait_for(|| f.old_output_entered.load(Ordering::SeqCst));
        // Do not stall transport/capture barriers behind the pending audio open.
        e.revoke_microphone();
        // Probe ownership between worker polls. A real-time Pull intentionally
        // returns silence if the worker is holding the output or receive lock.
        let resume = pause_voice_worker(&f);
        let mut reference = Mixer::new(1.0);
        w17_seed_mixes(&mut [&mut e.shared.receive.lock().unwrap().mix, &mut reference]);
        let mut expected = [0.0; FRAME];
        for _ in 0..16 {
            assert_eq!(w17_sample_output(&f, 1), [0.0; FRAME]);
        }
        let first = w17_sample_output(&f, 0);
        reference.pull(&mut expected);
        assert!(rms(&first) > 0.001);
        assert_eq!(first, expected, "pending B must not consume any of A's first frame");
        f.release_old_output.store(true, Ordering::SeqCst);
        resume.send(()).unwrap();
        assert!(matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(),
            EngineEvent::OutputDeviceApplied { request: 61, result: Err(error), .. } if error == "fake service refused B"));
        // The event reports the selection, not a guarantee that the worker
        // is idle. Observe the first post-rejection pull without retrying it.
        let resume = pause_voice_worker(&f);
        assert_eq!(w17_active(&e), Some(0));
        assert_eq!(e.with_active_output(|request, route| (request, route.id.clone())),
            Some((None, "speaker-A".to_owned())));
        assert_eq!(w17_sample_output(&f, 1), [0.0; FRAME], "late rejected B must stay silent");
        let second = w17_sample_output(&f, 0);
        reference.pull(&mut expected);
        assert!(rms(&second) > 0.001);
        assert_eq!(second, expected, "rejection must preserve A's next complete frame");
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
        resume.send(()).unwrap();
    }

    #[test]
    fn w17_loss_of_a_while_b_pending_is_silent_and_a_can_be_explicitly_reopened() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let (e, f, events) = engine(EngineConfig { output: Some("speaker-A".into()), ..Default::default() });
        wait_for(|| w17_active(&e) == Some(0));
        e.set_speakers(vec![937]);
        let packet = w40_numeric_packet();
        {
            let mut rx = e.shared.receive.lock().unwrap();
            let version = rx.version;
            for seq in 1..9 {
                assert!(rx.receive(version, 937, seq, &packet));
            }
        }
        // Leave the authorized output's queued audio unconsumed before loss.
        e.set_output_device_scoped(71, Some("denied-output".into()));
        wait_for(|| f.old_output_entered.load(Ordering::SeqCst));
        f.output_lives.lock().unwrap()[0].store(false, Ordering::Release);
        assert!(matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(), EngineEvent::NoSpeakers(_)));
        assert_eq!(w17_active(&e), None);
        let outage_version = {
            let mut rx = e.shared.receive.lock().unwrap();
            let version = rx.version;
            for seq in 9..17 {
                assert!(!rx.receive(version, 937, seq, &packet));
            }
            version
        };
        assert_eq!(rms(&w17_sample_output(&f, 0)), 0.0);
        assert_eq!(rms(&w17_sample_output(&f, 1)), 0.0);
        f.release_old_output.store(true, Ordering::SeqCst);
        assert!(matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(),
            EngineEvent::OutputDeviceApplied { request: 71, result: Err(_), .. }));
        e.set_output_device_scoped(72, Some("speaker-A".into()));
        match events.recv_timeout(Duration::from_secs(5)).unwrap() {
            EngineEvent::OutputDeviceApplied { request: 72, result: Ok(Some(route)), .. } => {
                assert_eq!(route.id, "speaker-A");
                assert_ne!(route.serial, 82);
            }
            other => panic!("expected the explicit A reopen, got {other:?}"),
        }
        {
            let mut rx = e.shared.receive.lock().unwrap();
            let now = rx.version;
            assert_ne!(outage_version, now);
            for seq in 17..25 {
                assert!(!rx.receive(outage_version, 937, seq, &packet));
            }
            for seq in 9..17 {
                rx.receive(now, 937, seq, &packet);
            }
            let mut frame = [1.0; FRAME];
            rx.mix.pull(&mut frame);
            assert_eq!(frame, [0.0; FRAME], "no carried queue, replay or stale batch");
            for seq in 17..25 {
                assert!(rx.receive(now, 937, seq, &packet));
            }
        }
        wait_for(|| rms(&w17_sample_output(&f, 2)) > 0.001);
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w15_late_output_cannot_claim_the_new_route() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,events)=engine(EngineConfig::default());
        wait_for(|| w17_active(&e) == Some(0));
        e.set_output_device_scoped(41,Some("old-output".into()));
        wait_for(|| f.old_output_entered.load(Ordering::SeqCst));
        e.set_output_device_scoped(42,Some("current-output".into()));
        f.release_old_output.store(true,Ordering::SeqCst);
        for expected in [41,42] {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::OutputDeviceApplied { request, selection, result } => {
                    assert_eq!(request,expected);
                    if expected==41 { assert!(result.is_err()); }
                    else {
                        assert_eq!(selection.as_deref(),Some("current-output"));
                        assert_eq!(result.unwrap().unwrap().id,"current-output");
                    }
                }
                other => panic!("expected only ordered speaker receipts, got {other:?}"),
            }
        }
        assert_eq!(e.with_active_output(|request, route| (request, route.id.clone())),Some((Some(42),"current-output".into())));
        w17_seed_output(&e);
        assert_eq!(rms(&w17_sample_output(&f, 0)), 0.0, "retired A must not receive PCM");
        assert_eq!(rms(&w17_sample_output(&f, 1)), 0.0, "late B must not receive PCM");
        assert!(rms(&w17_sample_output(&f, 2)) > 0.001, "C alone owns the queue");
        assert_eq!(f.opens.load(Ordering::SeqCst),0);
    }

    #[test]
    fn voice_v7_receiver_plays_encoded_synthetic_frames_without_microphone() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,_)=engine(EngineConfig::default());
        wait_for(|| e.with_active_output(|_, _| ()).is_some());
        e.set_speakers(vec![99]);
        // Wait for the worker to stamp ingress with this roster instead of
        // pushing a fake batch that was collected before the viewer joined.
        e.barrier();
        let mut enc=Encoder::new().unwrap();
        for seq in 0..8usize {
            let mut packet=[0u8;500];
            let n=enc.encode(&synthetic_speech(seq),&mut packet).unwrap();
            f.events.lock().unwrap().push(LinkEvent::Audio{ssrc:99,seq:seq as u64,payload:packet[..n].to_vec()});
        }
        let mut max_rms=0.0f32;
        wait_for(|| {
            if let Some(pull)=f.pulls.lock().unwrap().last_mut() {
                let mut out=[0f32;FRAME];pull(&mut out);max_rms=max_rms.max(rms(&out));
            }
            max_rms>0.001
        });
        assert_eq!(f.opens.load(Ordering::SeqCst),0);
        assert_eq!(f.writes.load(Ordering::SeqCst),0);
        drop(e);
    }

    #[test]
    fn w29_first_receive_rebind_packet_loss_and_reordered_members() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let call = proof_context(1).call;
        let (e, f, _) = engine_bound(EngineConfig::default(), Some(call));
        wait_for(|| w17_active(&e) == Some(0));
        let a = ReceiveMember { who: 11, revision: 1, ssrc: 7, gain: 2.0, muted: true };
        let b = ReceiveMember { who: 22, revision: 2, ssrc: 8, gain: 0.0, muted: false };
        assert!(e.set_receive_members(call, vec![b, a]));
        let old = {
            let mut r = e.shared.receive.lock().unwrap();
            let v = r.version;
            // Empty payloads exercise the real admission function without audio.
            assert!(!r.receive(v, 7, 1, &[])); // first packet muted
            assert!(!r.receive(v, 8, 1, &[])); // first packet zero gain
            assert!(!r.receive(v, 99, 1, &[])); // not a member
            v
        };
        assert!(e.set_receive_members(call, vec![a, b]));
        assert_eq!(e.shared.receive.lock().unwrap().version, old, "order is not an identity");
        let different = ptt::PadCall { generation: call.generation + 1, ..call };
        assert!(!e.set_receive_members(different, Vec::new()));
        // Bare compatibility controls must not mutate an actor-owned stream.
        e.set_person_muted(7, false); e.set_speakers(vec![7, 99]); e.set_person_gain(8, 1.0);
        assert_eq!(e.shared.receive.lock().unwrap().version, old);
        let replacement = ReceiveMember { who: 33, revision: 3, gain: 0.25, muted: false, ..a };
        assert!(e.set_receive_members(call, vec![replacement]));
        {
            let mut r = e.shared.receive.lock().unwrap();
            let now = r.version;
            assert_ne!(now, old);
            assert!(!r.receive(old, 7, 2, &[]));  // old poll's same SSRC
            assert!(!r.receive(now, 8, 5, &[]));  // left while packets were missing
            assert!(r.receive(now, 7, 8, &[]));   // gap does not grant another SSRC
            assert_eq!(r.members, vec![replacement]);
        }
        // Fill only the numeric fake mixer, then rebind the same SSRC.
        // No real device or packet is used. The new owner must not hear its
        // predecessor's queued PCM even with identical audible settings.
        {
            let mut enc = Encoder::new().unwrap();
            let mut r = e.shared.receive.lock().unwrap();
            let v = r.version;
            for seq in 0..8 {
                let mut packet = [0; 500];
                let n = enc.encode(&synthetic_speech(seq), &mut packet).unwrap();
                assert!(r.receive(v, 7, seq as u64, &packet[..n]));
            }
        }
        assert!(e.set_receive_members(call, vec![ReceiveMember { who: 44, revision: 4, ..replacement }]));
        let mut out = [1.0; FRAME];
        e.shared.receive.lock().unwrap().mix.pull(&mut out);
        assert_eq!(out, [0.0; FRAME]);
        assert!(e.set_receive_members(call, Vec::new()));
        assert!(!e.shared.receive.lock().unwrap().admits(old, 7));
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
        assert_eq!(f.writes.load(Ordering::SeqCst), 0);
    }

    fn w40_numeric_packet() -> Vec<u8> {
        let mut encoder = Encoder::new().unwrap();
        let mut packet = [0; 500];
        let n = encoder.encode(&synthetic_speech(3), &mut packet).unwrap();
        packet[..n].to_vec()
    }

    fn w40_receive_policy() -> (ReceivePolicy, ReceiveMember) {
        let member = ReceiveMember { who: 11, revision: 1, ssrc: 7, gain: 1.0, muted: false };
        let mut rx = ReceivePolicy { scope: Some(proof_context(1).call), version: 0, receive_epochs: HashMap::new(),
            members: Vec::new(), output_ready: true, mix: Mixer::new(1.0) };
        rx.replace(vec![member]);
        (rx, member)
    }

    #[test]
    fn w52_multi_receive_continuous_peer_survives_other_mute_leave_and_rejoin() {
        let packet = w40_numeric_packet();
        let (mut rx, a) = w40_receive_policy();
        let b = ReceiveMember { who: 22, revision: 1, ssrc: 8, gain: 0.5, muted: false };
        assert!(rx.replace(vec![a,b]));
        let old = rx.version;
        let (mut ref_b, _) = w40_receive_policy();
        ref_b.replace(vec![b]);
        // An actual batch began before A's mute, and A already owns queued
        // speech. The synchronous personal cut clears that buffer; B's
        // untouched authenticated stream may still consume its in-flight
        // frames and must equal a B-only real mixer, not be silenced by A.
        for seq in 1..5 { assert!(rx.receive(old, a.ssrc, seq, &packet)); }
        assert!(rx.replace(vec![ReceiveMember { muted: true, ..a }, b]));
        let mut heard = false;
        for tick in 0..24_u64 {
            let seq = 20 + tick;
            assert!(!rx.receive(old, a.ssrc, seq, &packet));
            assert!(rx.receive(old, b.ssrc, seq, &packet), "unchanged B's exact step survives a personal cut");
            assert!(ref_b.receive(ref_b.version, b.ssrc, seq, &packet));
            let mut out = [0.0; FRAME];
            let mut expected = [0.0; FRAME];
            let at = Instant::now();
            // Pull synthetic memory only; both references use the same
            // monotonic time, and actual receive() stamps each packet.
            rx.mix.pull_at(&mut out, at);
            ref_b.mix.pull_at(&mut expected, at);
            assert_eq!(out, expected, "muted A must contribute no samples");
            heard |= rms(&out) > 0.001;
        }
        assert!(heard, "the peer really played despite long silent A");
        let muted_step = rx.version;
        assert!(rx.replace(vec![a,b]));
        // A packet from the muted poll arrives even after unmute. Retire
        // its known sequence under the same membership, never mix it.
        assert!(!rx.receive(muted_step, a.ssrc, 60, &packet));
        for seq in [59,60] { rx.receive(rx.version, a.ssrc, seq, &packet); }
        for seq in 44..48 {
            assert!(rx.receive(old, b.ssrc, seq, &packet));
            assert!(ref_b.receive(ref_b.version, b.ssrc, seq, &packet));
        }
        let mut out = [0.0; FRAME];
        let mut expected = [0.0; FRAME];
        let now = Instant::now();
        rx.mix.pull_at(&mut out, now);
        ref_b.mix.pull_at(&mut expected, now);
        assert_eq!(out, expected, "late pre-unmute samples never join B");

        assert!(rx.replace(vec![b]));
        assert!(!rx.receive(old, a.ssrc, 10000, &packet));
        let rejoined = ReceiveMember { revision: 2, gain: 0.25, ..a };
        assert!(rx.replace(vec![rejoined,b]));
        assert!(!rx.receive(old, a.ssrc, 10000, &packet));
        assert!(!rx.receive(muted_step, a.ssrc, 10001, &packet));
        assert!(rx.receive(old, b.ssrc, 48, &packet), "departure/rejoin of A never changes B's interval");
        // New A has no old high watermark or predictor; compare with a
        // fresh incarnation alone to avoid relying on sum order.
        assert!(rx.replace(vec![rejoined]));
        let (mut fresh, _) = w40_receive_policy();
        fresh.replace(vec![rejoined]);
        for seq in 1..6 {
            assert!(rx.receive(rx.version, rejoined.ssrc, seq, &packet));
            assert!(fresh.receive(fresh.version, rejoined.ssrc, seq, &packet));
        }
        let mut heard_new = false;
        let at = Instant::now();
        for _ in 0..3 {
            rx.mix.pull_at(&mut out, at);
            fresh.mix.pull_at(&mut expected, at);
            assert_eq!(out, expected);
            heard_new |= rms(&out) > 0.001;
        }
        assert!(heard_new, "replacement accepts only its fresh low sequence epoch");
    }

    #[test]
    fn w52_receive_person_epoch_does_not_cross_global_or_replacement_boundary() {
        let packet = w40_numeric_packet();
        let (mut rx, a) = w40_receive_policy();
        let b = ReceiveMember { who: 22, revision: 1, ssrc: 8, gain: 1.0, muted: false };
        rx.replace(vec![a,b]);
        let old = rx.version;
        rx.replace(vec![ReceiveMember { gain: 0.0, ..a }, b]);
        let zero = rx.version;
        rx.replace(vec![a,b]);
        assert!(!rx.receive(old, a.ssrc, 20, &packet));
        assert!(!rx.receive(zero, a.ssrc, 21, &packet));
        assert!(rx.receive(old, b.ssrc, 1, &packet));
        // The stale muted-step sequence blocked even a current replay.
        for seq in [20,21] { rx.receive(rx.version, a.ssrc, seq, &packet); }
        // Replace A while the old transport step reports Lost/Back/audio.
        // Its old sequence cannot set the new A floor, but unchanged B's
        // identified boundary packets are permanently retired.
        let step = rx.version;
        let replacement = ReceiveMember { revision: 2, ..a };
        rx.replace(vec![replacement,b]);
        let events = vec![LinkEvent::Lost,
            LinkEvent::Audio { ssrc: a.ssrc, seq: 500, payload: packet.clone() },
            LinkEvent::Audio { ssrc: b.ssrc, seq: 500, payload: packet.clone() },
            LinkEvent::Back];
        rx.discard_boundary_batch(step, &events);
        assert!(!rx.receive(step, b.ssrc, 501, &packet), "global cut invalidates even unchanged B");
        let (mut fresh_a, _) = w40_receive_policy();
        fresh_a.replace(vec![replacement]);
        for seq in 1..5 {
            assert!(rx.receive(rx.version, replacement.ssrc, seq, &packet));
            assert!(fresh_a.receive(fresh_a.version, replacement.ssrc, seq, &packet));
        }
        for seq in [499,500] { rx.receive(rx.version, b.ssrc, seq, &packet); }
        // New A is audible at fresh low sequences while B's old boundary
        // packets produce exactly zero contribution.
        let mut out = [0.0; FRAME];
        let mut expected = [0.0; FRAME];
        let mut heard = false;
        for _ in 0..3 {
            let now = Instant::now();
            rx.mix.pull_at(&mut out, now);
            fresh_a.mix.pull_at(&mut expected, now);
            assert_eq!(out, expected);
            heard |= rms(&out) > 0.001;
        }
        assert!(heard, "new A low sequence survived old mixed loss batch");
        rx.replace(vec![b]);
        rx.mix.pull(&mut out);
        assert_eq!(out, [0.0; FRAME], "B's exact old boundary receipt cannot resurrect");
        for seq in 501..505 { assert!(rx.receive(rx.version, b.ssrc, seq, &packet)); }
        assert!((0..3).any(|_| { rx.mix.pull(&mut out); rms(&out) > 0.001 }));
        let before = rx.version;
        rx.set_deaf(true);
        rx.set_deaf(false);
        assert!(!rx.receive(before, b.ssrc, 505, &packet));
        rx.mix.pull(&mut out);
        assert_eq!(out, [0.0; FRAME]);
        let before = rx.version;
        rx.set_output_ready(false);
        rx.activate_output();
        assert!(!rx.receive(before, b.ssrc, 506, &packet));
        assert!(!rx.receive(rx.version.saturating_add(1), b.ssrc, 507, &packet), "future stamp is never proof");
    }

    #[test]
    fn w52_member_ack_binds_playback_worker_and_withdraws_only_one_live_field() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let call = proof_context(1).call;
        let (e, fake, _) = engine_bound(EngineConfig::default(), Some(call));
        wait_for(|| e.shared.revise_member_output(|out, rx| member_output(&e.shared, out, rx, call).is_some()));
        let first = ReceiveMember { who: 11, ssrc: 7, revision: 1, gain: 1.0, muted: false };
        let other = ReceiveMember { who: 12, ssrc: 8, revision: 2, gain: 0.5, muted: false };
        assert!(e.set_receive_members(call, vec![first, other]));
        let down = ReceiveMember { gain: 0.25, ..first };
        let (tx, rx) = mpsc::channel();
        let proof = e.change_member_tracked(call, first, down,
            move |ok| { let _ = tx.send(ok); }).unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        assert_eq!(proof.with_current(&e, || 25), Some(25));
        let other = ReceiveMember { gain: 0.625, ..other };
        assert!(e.set_receive_members(call, vec![down, other]));
        assert_eq!(proof.with_current(&e, || 25), Some(25), "a peer's gain is independent");
        // A delayed post-install ACK cannot authorize the reducer after
        // disabling and re-enabling the output, even with the same pins.
        e.set_deaf(true);
        e.set_deaf(false);
        assert!(proof.with_current(&e, || ()).is_none());
        proof.withdraw();
        {
            let mut r = e.shared.receive.lock().unwrap();
            assert!(r.has_member_controls(first) && r.has_member_controls(other));
            let mut pcm = [1.0; FRAME];
            r.mix.pull(&mut pcm);
            assert_eq!(pcm, [0.0; FRAME]);
        }

        let mute = ReceiveMember { muted: true, ..first };
        let (tx, rx) = mpsc::channel();
        let mute_proof = e.change_member_tracked(call, first, mute,
            move |ok| { let _ = tx.send(ok); }).unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        assert_eq!(mute_proof.with_current(&e, || true), Some(true));
        let rebound = ReceiveMember { revision: 3, gain: 0.75, muted: true, ..first };
        assert!(e.set_receive_members(call, vec![other]));
        assert!(e.set_receive_members(call, vec![rebound, other]));
        assert!(mute_proof.with_current(&e, || ()).is_none());
        mute_proof.withdraw();
        assert!(e.shared.receive.lock().unwrap().has_member_controls(rebound));
        assert!(e.shared.receive.lock().unwrap().has_member_controls(other));
        let rejoined = ptt::PadCall { generation: call.generation + 1, ..call };
        assert!(e.change_member_tracked(rejoined, rebound, ReceiveMember { muted: false, ..rebound },
            |_| panic!("stale call acknowledged")).is_none());
        e.set_output_gain(0.0);
        assert!(e.change_member_tracked(call, rebound, ReceiveMember { muted: false, ..rebound },
            |_| panic!("disabled output acknowledged")).is_none());
        let (replacement, fresh, _) = engine_bound(EngineConfig::default(), Some(rejoined));
        assert!(mute_proof.with_current(&replacement, || ()).is_none());
        assert_eq!(fake.opens.load(Ordering::SeqCst) + fresh.opens.load(Ordering::SeqCst), 0);
        assert_eq!(fake.writes.load(Ordering::SeqCst) + fresh.writes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn w52_full_member_policy_cannot_ack_an_omitted_or_normalized_stream() {
        let (mut rx, _) = w40_receive_policy();
        let members: Vec<_> = (1..=65u32).map(|ssrc| ReceiveMember {
            who: u64::from(ssrc), revision: 1, ssrc, gain: 0.75, muted: false,
        }).collect();
        assert!(!rx.replace(members.clone()));
        assert_eq!(rx.members.as_slice(), &members[..64]);
        let installed = rx.version;
        assert!(!rx.replace(members));
        assert_eq!(rx.version, installed);
        assert!(!rx.admits(installed, 65));
        let mut exact = rx.members.clone();
        assert!(rx.replace(exact.clone()));
        exact[0].gain = f32::NAN;
        assert!(!rx.replace(exact));
        assert_eq!(rx.members[0].gain, 0.0);
        assert_eq!(rx.members[1].gain, 0.75);
        let duplicate = rx.members[1];
        assert!(!rx.replace(vec![duplicate, duplicate]));
        assert!(rx.members.is_empty());
        assert!(!rx.replace(vec![duplicate, duplicate]));
        assert!(rx.replace(Vec::new()));
        rx.version = u64::MAX;
        assert!(!rx.replace(vec![duplicate]));
        assert!(rx.members.is_empty());
        let mut silence = [1.0; FRAME];
        rx.mix.pull(&mut silence);
        assert_eq!(silence, [0.0; FRAME]);
    }

    #[test]
    fn w40_same_stream_mute_and_zero_gain_retain_floor_new_membership_does_not() {
        let packet = w40_numeric_packet();
        for mute in [true, false] {
            let (mut rx, member) = w40_receive_policy();
            for seq in 1..9 { assert!(rx.receive(rx.version, 7, seq, &packet)); }
            rx.replace(vec![if mute {
                ReceiveMember { muted: true, ..member }
            } else {
                ReceiveMember { gain: 0.0, ..member }
            }]);
            // Actual queued PCM is cut even with no callback during mute.
            let mut out = [1.0; FRAME];
            rx.mix.pull(&mut out);
            assert_eq!(out, [0.0; FRAME]);
            for seq in 20..28 { assert!(!rx.receive(rx.version, 7, seq, &packet)); }
            rx.replace(vec![member]);
            // The transport's loss window is accounting, not local replay
            // rejection. A late old packet must not rebuild the prebuffer.
            for seq in 20..28 { rx.receive(rx.version, 7, seq, &packet); }
            for _ in 0..3 {
                rx.mix.pull(&mut out);
                assert_eq!(out, [0.0; FRAME]);
            }
            for seq in 30..38 { assert!(rx.receive(rx.version, 7, seq, &packet)); }
            assert!((0..4).any(|_| { rx.mix.pull(&mut out); rms(&out) > 0.001 }));

            // Same account rejoins with new revision/SSRC lease. There is no
            // old gain or replay floor in the replacement, even with the
            // same numeric SSRC and reset sequence.
            let departed_version = rx.version;
            rx.replace(Vec::new());
            let next = ReceiveMember { revision: 2, gain: 0.25, ..member };
            rx.replace(vec![next]);
            rx.mix.pull(&mut out);
            assert_eq!(out, [0.0; FRAME]);
            assert!(!rx.receive(departed_version, 7, 99, &packet));
            let (mut fresh, _) = w40_receive_policy();
            fresh.replace(vec![next]);
            for seq in 1..9 {
                rx.receive(rx.version, 7, seq, &packet);
                fresh.receive(fresh.version, 7, seq, &packet);
            }
            let mut reference = [0.0; FRAME];
            let mut heard = false;
            for _ in 0..4 {
                rx.mix.pull(&mut out);
                fresh.mix.pull(&mut reference);
                assert_eq!(out, reference, "rejoin must equal a fresh exact-gain stream");
                heard |= rms(&out) > 0.001;
            }
            assert!(heard);
        }
    }

    #[test]
    fn w40_receive_batch_cuts_deaf_zero_and_loss_back_without_relabeling() {
        let packet = w40_numeric_packet();
        let (mut rx, member) = w40_receive_policy();
        let mut out = [1.0; FRAME];
        for deaf in [true, false] {
            let before = rx.version;
            if deaf { rx.set_deaf(true); rx.set_deaf(false); }
            else { rx.set_master(0.0); rx.set_master(1.0); }
            assert_ne!(rx.version, before);
            for seq in 2..10 { assert!(!rx.receive(before, 7, seq, &packet)); }
            rx.mix.pull(&mut out);
            assert_eq!(out, [0.0; FRAME], "in-flight old version after rapid reopen");
        }
        for seq in 10..18 { rx.receive(rx.version, 7, seq, &packet); }
        let step = rx.version;
        let mut batch = vec![LinkEvent::Lost, LinkEvent::Back];
        for seq in 18..26 { batch.push(LinkEvent::Audio { ssrc: 7, seq, payload: packet.clone() }); }
        rx.discard_boundary_batch(step, &batch);
        assert_ne!(rx.version, step);
        for seq in 18..26 {
            assert!(!rx.receive(step, 7, seq, &packet));
            rx.receive(rx.version, 7, seq, &packet);
        }
        rx.mix.pull(&mut out);
        assert_eq!(out, [0.0; FRAME], "mixed loss/recovery batch may never prebuffer");
        for seq in 27..35 { rx.receive(rx.version, 7, seq, &packet); }
        assert!((0..4).any(|_| { rx.mix.pull(&mut out); rms(&out) > 0.001 }));

        // A discontinuity stamped before a replacement cannot set its floor.
        let previous = rx.version;
        rx.replace(vec![ReceiveMember { revision: 3, ..member }]);
        rx.discard_boundary_batch(previous, &batch);
        for seq in 1..9 { rx.receive(rx.version, 7, seq, &packet); }
        assert!((0..4).any(|_| { rx.mix.pull(&mut out); rms(&out) > 0.001 }));
    }

    #[test]
    fn w40_disconnected_callback_cannot_consume_local_mixer() {
        let (mut rx, _) = w40_receive_policy();
        let packet = w40_numeric_packet();
        for seq in 1..9 { rx.receive(rx.version, 7, seq, &packet); }
        let shared = Arc::new(Shared {
            gate: Mutex::new(Gate::new(&EngineConfig::default())),
            receive: Mutex::new(rx), output: Mutex::new(OutputGate::default()),
            retired: AtomicBool::new(false), life: Mutex::default(),
        });
        let (_live, handle) = fake_retirement();
        assert!(shared.output.lock().unwrap().activate(0, None, fake_output_route(), handle));
        let mut pull = speaker_pull(shared.clone(), 0);
        let mut out = [1.0; FRAME];
        pull(&mut out);
        assert_eq!(out, [0.0; FRAME]);
        // Pure callback fixture: silence did not consume the queued frame.
        // The production Lost/Back path also clears that queue before reopen.
        shared.output.lock().unwrap().media_online = true;
        assert!((0..4).any(|_| { pull(&mut out); rms(&out) > 0.001 }));
    }

    #[test]
    fn w52_m25j_owned_callback_gap_fades_without_consuming_or_touching_replacement() {
        let packet = w40_numeric_packet();
        let (mut rx, original) = w40_receive_policy();
        let member = ReceiveMember { gain: 0.25, ..original };
        assert!(rx.replace(vec![member]));
        let (mut reference, _) = w40_receive_policy();
        assert!(reference.replace(vec![member]));
        for seq in 1..7 {
            assert!(rx.receive(rx.version, member.ssrc, seq, &packet));
            assert!(reference.receive(reference.version, member.ssrc, seq, &packet));
        }
        let shared = Arc::new(Shared {
            gate: Mutex::new(Gate::new(&EngineConfig::default())),
            receive: Mutex::new(rx), output: Mutex::new(OutputGate::default()),
            retired: AtomicBool::new(false), life: Mutex::default(),
        });
        let (_live, handle) = fake_retirement();
        {
            let mut output = shared.output.lock().unwrap();
            output.media_online = true;
            assert!(output.activate(0, None, fake_output_route(), handle));
        }
        let mut old_pull = speaker_pull(shared.clone(), 0);
        let mut actual = [0.0; FRAME];
        let mut expected = [0.0; FRAME];
        old_pull(&mut actual);
        reference.mix.pull(&mut expected);
        assert_eq!(actual, expected);
        assert!(rms(&actual) > 0.0);

        // Both lock contention and incompatible sample count are genuinely
        // silent, not an advance of the jitter buffer or decoder.
        {
            let _held = shared.output.lock().unwrap();
            old_pull(&mut actual);
            assert_eq!(actual, [0.0; FRAME]);
        }
        {
            let _held = shared.receive.lock().unwrap();
            old_pull(&mut actual);
            assert_eq!(actual, [0.0; FRAME]);
        }
        let mut wrong = [1.0; FRAME - 1];
        old_pull(&mut wrong);
        assert_eq!(wrong, [0.0; FRAME - 1]);
        reference.mix.pull(&mut expected);
        old_pull(&mut actual);
        for (index, (&resumed, &continuous)) in actual.iter().zip(&expected).enumerate() {
            let factor = (index + 1) as f32 / FRAME as f32;
            assert!((resumed - continuous * factor).abs() < 1e-6, "sample {index}");
        }
        assert!(rms(&actual) > 0.0);
        old_pull(&mut []); // no samples emitted; must not restart the ramp
        reference.mix.pull(&mut expected);
        old_pull(&mut actual);
        assert_eq!(actual, expected, "only one real tick ramps");

        // The same numeric SSRC on a new binding/output must not inherit
        // the previous callback's outstanding gap, queued PCM or sequence.
        {
            let _held = shared.output.lock().unwrap();
            old_pull(&mut actual);
            assert_eq!(actual, [0.0; FRAME]);
        }
        let replacement = ReceiveMember { revision: 2, ..member };
        let (_new_live, new_handle) = fake_retirement();
        {
            let mut output = shared.output.lock().unwrap();
            output.latest_request = 1;
            assert!(output.activate(1, None, fake_output_route(), new_handle));
            let mut rx = shared.receive.lock().unwrap();
            let old_version = rx.version;
            rx.activate_output();
            assert!(rx.replace(vec![replacement]));
            assert!(!rx.receive(old_version, member.ssrc, 9999, &packet));
            for seq in 1..5 {
                let replacement_version = rx.version;
                assert!(rx.receive(replacement_version, replacement.ssrc, seq, &packet));
            }
        }
        let (mut fresh, _) = w40_receive_policy();
        assert!(fresh.replace(vec![replacement]));
        for seq in 1..5 { assert!(fresh.receive(fresh.version, replacement.ssrc, seq, &packet)); }
        old_pull(&mut actual);
        assert_eq!(actual, [0.0; FRAME], "retired callback cannot consume or ramp a replacement");
        let mut new_pull = speaker_pull(shared.clone(), 1);
        for _ in 0..2 {
            fresh.mix.pull(&mut expected);
            new_pull(&mut actual);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn m29e_leave_cancels_native_input_result_before_actor_can_arm_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let friend = proof_context(1);
        let (old, first, events) = engine_bound(EngineConfig::default(), Some(friend.call));
        first.input_serial.store(77, Ordering::SeqCst);
        first.block_input_open.store(true, Ordering::SeqCst);
        authorize_proof(&old, friend);
        wait_for(|| first.input_open_entered.load(Ordering::SeqCst));
        let resume = pause_voice_worker(&first);
        first.release_input_open.store(true, Ordering::Release);
        let prepared = || old.shared.life.lock().unwrap().stream.as_ref().and_then(|w| w.upgrade());
        wait_for(|| prepared().is_some());
        let stream = prepared().unwrap();
        let job = old.shared.life.lock().unwrap().opening.as_ref().unwrap().upgrade().unwrap();
        let live = first.input_lives.lock().unwrap()[0].clone();
        assert!(live.load(Ordering::Acquire));
        assert!(!stream.armed.load(Ordering::Acquire));
        assert!(!job.load(Ordering::Acquire));
        old.retire_call();
        assert!(job.load(Ordering::Acquire));
        assert!(!live.load(Ordering::Acquire));
        assert!(!stream.armed.load(Ordering::Acquire));
        resume.send(()).unwrap();
        drop(old);
        assert!(!events.try_iter().any(|e| matches!(e, EngineEvent::InputCaptureOpened(_))));
        assert_eq!(first.wire.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn m44r_retired_room_cannot_publish_last_transport_batch_after_rejoin() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let before = proof_context(1);
        let member = ReceiveMember { who: 42, revision: 1, ssrc: 7, gain: 1.0, muted: false };
        let packet = w40_numeric_packet(); // synthetic, in-memory Opus only
        let (old, fixture, events) = engine_bound(EngineConfig::default(), Some(before.call));
        wait_for(|| w17_active(&old) == Some(0));
        assert!(old.set_receive_members(before.call, vec![member]));
        fixture.input_serial.store(77, Ordering::SeqCst);
        authorize_proof(&old, before);
        let old_input = next_opened(&events);

        // Finish the first step, then arm a second fence with the next batch
        // already queued. The second pause is *after* the transport removed it
        // from its queue but *before* the worker dispatches Lost/Back/Audio.
        let release_first = pause_voice_worker(&fixture);
        fixture.events.lock().unwrap().extend([
            LinkEvent::Lost, LinkEvent::Back,
            LinkEvent::Audio { ssrc: member.ssrc, seq: 901, payload: packet.clone() },
        ]);
        let (ready, paused) = mpsc::channel();
        let (release_batch, resume) = mpsc::channel();
        assert!(fixture.step_boundary.lock().unwrap().replace((ready, resume)).is_none());
        release_first.send(()).unwrap();
        paused.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(fixture.events.lock().unwrap().is_empty());
        old.retire_call();
        assert!(!old.input_capture_is_current(&old_input));
        let next = ptt::PadCall { target: ptt::PadTarget::Room { group: 12, room: 13 },
            generation: before.call.generation + 1, ..before.call };
        let (new, second, _) = engine_bound(EngineConfig::default(), Some(next));
        wait_for(|| w17_active(&new) == Some(0));
        assert!(new.set_receive_members(next, vec![member])); // same person & SSRC
        assert_eq!(w17_sample_output(&second, 0), [0.0; FRAME]);
        release_batch.send(()).unwrap();
        drop(old); // old worker has drained or discarded its retained batch
        let late: Vec<_> = events.try_iter().collect();
        assert!(!late.iter().any(|e| matches!(e, EngineEvent::Connected | EngineEvent::MediaLost |
            EngineEvent::MediaBack | EngineEvent::NoMic(_) | EngineEvent::NoSpeakers(_))),
            "post-leave call edge: {late:?}");
        assert!(late.contains(&EngineEvent::InputCaptureClosed(old_input)));
        assert_eq!(w17_sample_output(&fixture, 0), [0.0; FRAME]);
        assert_eq!(w17_sample_output(&second, 0), [0.0; FRAME]);
        assert_eq!(second.opens.load(Ordering::SeqCst), 0, "listen-only rejoin cannot grant input");

        let mut rx = new.shared.receive.lock().unwrap();
        let version = rx.version;
        for seq in 1..9 { assert!(rx.receive(version, member.ssrc, seq, &packet)); }
        drop(rx);
        wait_for(|| rms(&w17_sample_output(&second, 0)) > 0.001);
        assert_eq!(second.opens.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn m44r_leave_between_loss_and_recovery_keeps_close_not_live_room_notices() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let context = proof_context(3);
        let fixture = Arc::new(FakeState::default());
        fixture.events.lock().unwrap().push(LinkEvent::Connected);
        let (tx, events) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let engine = Engine::start_bound(Box::new(FakeTransport(fixture.clone())),
            EngineConfig::default(), Box::new(FakeAudio(fixture.clone())), Some(context.call),
            Box::new(move |event| {
                let loss = event == EngineEvent::MediaLost;
                let _ = tx.send(event);
                // A posted Lost is visible and the actor can leave before Back.
                if loss { let _ = resume.recv_timeout(Duration::from_secs(5)); }
            }), None);
        assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap(), EngineEvent::Connected);
        wait_for(|| w17_active(&engine) == Some(0));
        fixture.input_serial.store(77, Ordering::SeqCst);
        authorize_proof(&engine, context);
        let proof = next_opened(&events);
        fixture.events.lock().unwrap().extend([LinkEvent::Lost, LinkEvent::Back]);
        loop {
            if events.recv_timeout(Duration::from_secs(5)).unwrap() == EngineEvent::MediaLost { break; }
        }
        engine.retire_call();
        release.send(()).unwrap();
        drop(engine);
        let tail: Vec<_> = events.try_iter().collect();
        assert!(tail.contains(&EngineEvent::InputCaptureClosed(proof)));
        assert!(!tail.iter().any(|e| matches!(e, EngineEvent::MediaBack | EngineEvent::NoMic(_)
            | EngineEvent::NoSpeakers(_))), "post-leave remainder of boundary batch: {tail:?}");
        assert_eq!(fixture.wire.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn m29e_friend_leave_seals_input_before_old_worker_exits_into_new_room() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let friend = proof_context(1);
        let room = InputCaptureContext {
            call: ptt::PadCall { target: ptt::PadTarget::Room { group: 12, room: 13 },
                generation: friend.call.generation + 1, ..friend.call },
            setup: friend.setup + 1, ..friend
        };
        let member = ReceiveMember { who: 42, revision: 1, ssrc: 7, gain: 1.0, muted: false };
        let frame = w40_numeric_packet();
        let (old, first, events) = engine_bound(EngineConfig::default(), Some(friend.call));
        wait_for(|| w17_active(&old) == Some(0));
        first.input_serial.store(77, Ordering::SeqCst);
        authorize_proof(&old, friend);
        let old_proof = next_opened(&events);
        assert!(old.input_capture_is_current(&old_proof));
        assert!(old.set_receive_members(friend.call, vec![member]));
        let resume = pause_voice_worker(&first);
        let push = |engine: &Engine, base: u64| {
            let mut rx = engine.shared.receive.lock().unwrap();
            let version = rx.version;
            for seq in base..base + 8 { assert!(rx.receive(version, member.ssrc, seq, &frame)); }
        };
        push(&old, 900);
        let input = first.input_lives.lock().unwrap()[0].clone();
        assert!(input.load(Ordering::Acquire));
        old.retire_call();
        assert!(!input.load(Ordering::Acquire), "Leave must seal the native input before worker cleanup");
        assert_eq!(first.closes.load(Ordering::SeqCst), 0, "the old worker is still paused");
        assert!(!old.input_capture_is_current(&old_proof));
        assert!(old.shared.receive.lock().unwrap().members.is_empty());
        assert_eq!(w17_sample_output(&first, 0), [0.0; FRAME]);

        let (fresh, second, fresh_events) = engine_bound(EngineConfig::default(), Some(room.call));
        wait_for(|| w17_active(&fresh) == Some(0));
        second.input_serial.store(77, Ordering::SeqCst); // deliberately reuse the same device
        fresh.set_transmit(true);
        fresh.set_muted(false);
        assert!(fresh.shared.gate.lock().unwrap().current().is_none(), "a new room is not consent");
        assert!(!fresh.input_capture_is_current(&old_proof));
        assert!(fresh.grant_microphone_with_preference(room, None));
        let new_proof = next_opened(&fresh_events);
        assert_eq!(new_proof.context, room);
        assert!(fresh.set_receive_members(room.call, vec![member]));
        push(&fresh, 1); // same SSRC, fresh sequence interval
        resume.send(()).unwrap();
        drop(old);
        assert!(first.closed.load(Ordering::Acquire));
        assert_eq!(first.wire.load(Ordering::SeqCst), 0);
        assert!(fresh.input_capture_is_current(&new_proof));
        assert!(second.input_lives.lock().unwrap()[0].load(Ordering::Acquire));
        assert_eq!(w17_active(&fresh), Some(0));
        wait_for(|| rms(&w17_sample_output(&second, 0)) > 0.001);
    }

    #[test]
    fn w29_retired_engine_cannot_pull_accept_or_reset_replacement_key() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let call = proof_context(1).call;
        let (old, f, _) = engine_bound(EngineConfig::default(), Some(call));
        wait_for(|| w17_active(&old) == Some(0));
        let m = ReceiveMember { who: 42, revision: 1, ssrc: 7, gain: 1.0, muted: false };
        assert!(old.set_receive_members(call, vec![m]));
        old.revoke_microphone(); // mic alone never disables listening
        assert_eq!(old.shared.receive.lock().unwrap().members, vec![m]);
        assert_eq!(w17_active(&old), Some(0));
        assert!(f.output_lives.lock().unwrap()[0].load(Ordering::Acquire));
        old.set_output_device_scoped(123, Some("old-output".into()));
        wait_for(|| f.old_output_entered.load(Ordering::SeqCst));
        // Leave returns even while this deliberately slow candidate is alive.
        old.retire_call();
        assert!(!f.release_old_output.load(Ordering::SeqCst));
        assert!(!f.output_lives.lock().unwrap()[0].load(Ordering::Acquire));
        assert_eq!(w17_active(&old), None);
        assert!(old.shared.receive.lock().unwrap().members.is_empty());
        assert!(!old.set_receive_members(call, vec![m]));
        assert_eq!(w17_sample_output(&f, 0), [0.0; FRAME]);
        let next = ptt::PadCall { epoch: call.epoch + 1, ..call };
        let (_new, _, _) = engine_bound(EngineConfig::default(), Some(next));
        let epoch = ptt::pad_generation();
        assert!(ptt::publish_pad(epoch, next, "PadL3", true));
        f.release_old_output.store(true, Ordering::Release);
        drop(old); // stale worker teardown/Drop must leave the new input untouched
        assert_eq!(ptt::pad_generation(), epoch);
        assert!(ptt::is_down("PadL3"));
        assert_eq!(f.opens.load(Ordering::SeqCst), 0);
        assert_eq!(f.writes.load(Ordering::SeqCst), 0);
    }

    // Deterministic seam: route() returns the exact snapshot, then the
    // candidate's native retirement handle becomes false before activate().
    struct RetiresAfterSnapshot {
        route: DeviceRoute,
        live: Arc<AtomicBool>,
        retire_on_read: bool,
    }
    impl Stream for RetiresAfterSnapshot {
        fn route(&self)->Option<DeviceRoute>{
            if !self.live.load(Ordering::Acquire){return None;}
            let route=self.route.clone();
            if self.retire_on_read {self.live.store(false,Ordering::Release);}
            Some(route)
        }
    }
    fn candidate(generation:u64,retire_on_read:bool)->(Speakers,Arc<AtomicBool>){
        let route=DeviceRoute{id:"fixture-speaker".into(),serial:generation+81,instance:7};
        let live=Arc::new(AtomicBool::new(true));
        let read=live.clone();let retire=live.clone();
        let retirement=OutputRetirement::with_frame_control(
            move||retire.store(false,Ordering::Release),move||read.load(Ordering::Acquire),||{});
        (Speakers{generation,route:route.clone(),stream:Box::new(RetiresAfterSnapshot{
            route,live:live.clone(),retire_on_read}),retirement},live)
    }
    fn rearm_fixture()->Shared {
        Shared{
            gate:Mutex::new(Gate::new(&EngineConfig::default())),
            receive:Mutex::new(ReceivePolicy{scope:None,version:0,receive_epochs:HashMap::new(),
                members:Vec::new(),output_ready:false,mix:Mixer::new(1.0)}),
            output:Mutex::new(OutputGate{media_online:true,..OutputGate::default()}),
            retired:AtomicBool::new(false),life:Mutex::default(),
        }
    }
    #[test]
    fn w52_output_hotswap_late_graph_rearms_only_new_exact_private_route() {
        let shared=rearm_fixture();
        let now=Instant::now();
        let original=OutputRequest{generation:0,request:Some(42),device:Some("private-headset".into()),recovery:false};
        let old=DeviceRoute{id:"private-headset".into(),serial:11,instance:2};
        let mut plan=OutputRecovery::new(&original,now);
        plan.accept_active(0,old.clone(),now);
        plan.schedule(now);
        let mut gate=shared.output.lock().unwrap();
        for delay in OUTPUT_RETRY_DELAYS {
            let due=plan.not_before.unwrap();
            assert!(due>=now+delay);
            let request=plan.reserve(&mut gate,due).unwrap();
            assert_eq!(request.device,original.device);
            assert!(request.recovery);
            plan.schedule(due);
        }
        assert!(plan.not_before.is_none());
        let due=plan.watch_after.unwrap();
        assert!(!plan.watch_due(&gate,due-Duration::from_millis(1)));
        assert!(plan.watch_due(&gate,due));
        // A different default or another endpoint with the same display
        // name never qualifies for this explicit preference.
        let speaker=DeviceRoute{id:"built-in-speakers".into(),serial:12,instance:2};
        assert!(!plan.observe_new_route(&gate,speaker,due));
        assert!(!plan.observe_new_route(&gate,old.clone(),due));
        assert!(!plan.observe_new_route(&gate,DeviceRoute{serial:0,..old.clone()},due));
        let returned=DeviceRoute{serial:13,..old.clone()};
        gate.media_online=false;
        assert!(!plan.observe_new_route(&gate,returned.clone(),due));
        gate.media_online=true;
        gate.latest_request+=1;
        assert!(!plan.observe_new_route(&gate,returned.clone(),due));
        gate.latest_request=plan.generation;
        assert!(plan.observe_new_route(&gate,returned.clone(),due));
        assert_eq!(plan.expected_route.as_ref(),Some(&returned));
        assert_eq!(plan.attempts,0);
        let next=plan.reserve(&mut gate,due).unwrap();
        assert_eq!(next.request,Some(42));
        assert_eq!(next.device.as_deref(),Some("private-headset"));
        assert_eq!(plan.expected_route.as_ref(),Some(&returned));
        plan.attempts=OUTPUT_RETRY_DELAYS.len();
        plan.schedule(due);
        assert!(!plan.observe_new_route(&gate,returned.clone(),due));
        let changed_core=DeviceRoute{instance:3,..returned.clone()};
        assert!(plan.observe_new_route(&gate,changed_core.clone(),due));
        assert_eq!(plan.expected_route.as_ref(),Some(&changed_core));
        assert_eq!(plan.watch_seen.len(),3);
        plan.attempts=OUTPUT_RETRY_DELAYS.len();
        plan.schedule(due);
        let fourth=DeviceRoute{serial:14,..changed_core};
        assert!(plan.observe_new_route(&gate,fourth,due));
        plan.attempts=OUTPUT_RETRY_DELAYS.len();
        plan.schedule(due);
        assert_eq!(plan.watch_seen.len(),OUTPUT_ROUTE_WATCH_LIMIT);
        assert!(!plan.watch_current(&gate),"flapping cannot buy endless retry budgets");
        // A default-follow plan can instead admit a truly new default,
        // but the resulting restart still pins the exact fresh identity.
        let mut follow=OutputRecovery::new(&OutputRequest{device:None,..original},now);
        follow.accept_active(0,old,now);
        follow.attempts=OUTPUT_RETRY_DELAYS.len();
        follow.schedule(now);
        let default_gate=OutputGate{media_online:true,..Default::default()};
        let default=DeviceRoute{id:"new-default".into(),serial:55,instance:2};
        assert!(follow.observe_new_route(&default_gate,default.clone(),now));
        assert_eq!(follow.expected_route.as_ref(),Some(&default));
    }

    #[test]
    fn w52_output_hotswap_watch_receipt_is_coalesced_and_rejects_lost_or_old_generation(){
        let shared=rearm_fixture();
        let now=Instant::now();
        let old=DeviceRoute{id:"usb".into(),serial:1,instance:1};
        let fresh=DeviceRoute{id:"usb".into(),serial:2,instance:1};
        let request=OutputRequest{generation:0,request:None,device:Some(old.id.clone()),recovery:false};
        let mut plan=OutputRecovery::new(&request,now);
        plan.accept_active(0,old,now);
        plan.attempts=OUTPUT_RETRY_DELAYS.len();
        plan.schedule(now);
        let mut switch=OutputSwitch{recovery:Some(plan),..Default::default()};
        let backend:Arc<dyn Backend>=Arc::new(FakeAudio(Arc::new(FakeState::default())));
        let make_watch=|generation,cancelled:bool,route:DeviceRoute|{
            let (tx,rx)=mpsc::channel();
            tx.send(Ok(route)).unwrap();
            OutputRouteWatch{generation,cancelled:Arc::new(AtomicBool::new(cancelled)),result:rx,worker:None}
        };
        switch.route_watch=Some(make_watch(0,false,fresh.clone()));
        switch.transport_lost(&shared);
        shared.output.lock().unwrap().media_online=true; // Back before receipt
        switch.poll_route_watch(&backend,&shared);
        assert!(switch.route_watch.is_none());
        assert!(switch.recovery.as_ref().unwrap().expected_route.is_none());
        switch.route_watch=Some(make_watch(99,false,fresh.clone()));
        switch.poll_route_watch(&backend,&shared);
        assert!(switch.recovery.as_ref().unwrap().expected_route.is_none());
        switch.route_watch=Some(make_watch(0,false,fresh.clone()));
        switch.poll_route_watch(&backend,&shared);
        assert_eq!(switch.recovery.as_ref().unwrap().expected_route,Some(fresh));
        assert!(shared.output.lock().unwrap().active.is_none(),"observation is not a media activation");
    }

    #[test]
    fn w52_output_hotswap_candidate_cannot_borrow_a_new_route_witness(){
        let shared=rearm_fixture();
        let now=Instant::now();
        let request=OutputRequest{generation:0,request:Some(8),device:None,recovery:false};
        let mut plan=OutputRecovery::new(&request,now);
        plan.accept_active(0,DeviceRoute{id:"old".into(),serial:2,instance:7},now);
        plan.attempts=OUTPUT_RETRY_DELAYS.len();
        plan.schedule(now);
        let pin=DeviceRoute{id:"fixture-speaker".into(),serial:123,instance:7};
        assert!(plan.observe_new_route(&shared.output.lock().unwrap(),pin.clone(),now));
        let request=plan.reserve(&mut shared.output.lock().unwrap(),now).unwrap();
        let mut switch=OutputSwitch{recovery:Some(plan),..Default::default()};
        let (tx,_rx)=mpsc::channel();
        let event:OnEvent=Box::new(move|e|{let _=tx.send(e);});
        let (different,_)=candidate(request.generation,false);
        assert_ne!(different.route,pin);
        switch.finish(request,Ok(different),&shared,&event);
        assert!(shared.output.lock().unwrap().active.is_none());
        assert!(switch.active.is_none());
        assert_eq!(switch.recovery.as_ref().unwrap().expected_route.as_ref(),Some(&pin));
        assert!(switch.recovery.as_ref().unwrap().not_before.is_some());
    }

    #[test]
    fn w52_route_snapshot_retirement_rearms_only_current_recovery_and_remaining_budget() {
        let shared=rearm_fixture();
        let (tx,rx)=mpsc::channel();
        let event:OnEvent=Box::new(move|e|{let _=tx.send(e);});
        let mut switch=OutputSwitch{recovers_output:true,..Default::default()};
        let (initial,live)=candidate(0,false);
        switch.finish(OutputRequest{generation:0,request:None,device:None,recovery:false},
            Ok(initial),&shared,&event);
        assert_eq!(shared.output.lock().unwrap().active_generation(),Some(0));
        live.store(false,Ordering::Release);
        switch.retire_if_invalid(&shared,&event);
        assert!(matches!(rx.try_recv(),Ok(EngineEvent::NoSpeakers(_))));
        let due=switch.recovery.as_ref().unwrap().not_before.unwrap();
        let first=switch.recovery.as_mut().unwrap().reserve(&mut shared.output.lock().unwrap(),due).unwrap();
        assert_eq!(first.generation,1);
        // Native candidate returns its valid route, then retires. It never owns
        // mixer; the old implementation returned before rearming not_before.
        let (race,retired)=candidate(1,true);
        switch.finish(first,Ok(race),&shared,&event);
        assert!(!retired.load(Ordering::Acquire));
        assert_eq!(shared.output.lock().unwrap().active_generation(),None);
        assert!(rx.try_recv().is_err(),"NoSpeakers once during continuous outage");
        let plan=switch.recovery.as_ref().unwrap();
        assert_eq!(plan.attempts,1);
        let due=plan.not_before.expect("same current recovery must rearm");
        assert!(switch.recovery.as_mut().unwrap().reserve(&mut shared.output.lock().unwrap(),
            due-Duration::from_millis(1)).is_none());
        let next=switch.recovery.as_mut().unwrap().reserve(&mut shared.output.lock().unwrap(),due).unwrap();
        assert_eq!(next.generation,2);
        assert_eq!(switch.recovery.as_ref().unwrap().attempts,2);
        let (good,live)=candidate(2,false);
        switch.finish(next,Ok(good),&shared,&event);
        assert!(live.load(Ordering::Acquire));
        assert_eq!(shared.output.lock().unwrap().active_generation(),Some(2));
        assert!(switch.recovery.as_ref().unwrap().not_before.is_none());
        // Same-generation retirement of a new ordinary candidate cannot
        // steal or silence a previously activated route.
        {
            let mut gate=shared.output.lock().unwrap();gate.latest_request=3;gate.pending_selection=Some(3);
        }
        switch.enqueue(OutputRequest{generation:3,request:Some(33),device:None,recovery:false},&event);
        let pending=switch.pending.take().unwrap();
        let (race,_)=candidate(3,true);
        switch.finish(pending,Ok(race),&shared,&event);
        assert!(matches!(rx.try_recv(),Ok(EngineEvent::OutputDeviceApplied{request:33,result:Err(_),..})));
        assert!(rx.try_recv().is_err());
        assert_eq!(shared.output.lock().unwrap().active_generation(),Some(2));
        assert!(live.load(Ordering::Acquire));
    }
    #[test]
    fn w52_route_snapshot_initial_failure_reports_once_and_stale_or_stopped_never_rearms() {
        let shared=rearm_fixture();
        let (tx,rx)=mpsc::channel();
        let event:OnEvent=Box::new(move|e|{let _=tx.send(e);});
        let mut switch=OutputSwitch{recovers_output:true,..Default::default()};
        for _ in 0..2 {
            let (race,_)=candidate(0,true);
            switch.finish(OutputRequest{generation:0,request:None,device:None,recovery:false},Ok(race),&shared,&event);
        }
        assert!(matches!(rx.try_recv(),Ok(EngineEvent::NoSpeakers(_))));
        assert!(rx.try_recv().is_err());
        assert!(switch.recovery.is_none());
        let initial=OutputRequest{generation:0,request:None,device:None,recovery:false};
        for stopped in [false,true] {
            let mut plan=OutputRecovery::new(&initial,Instant::now());
            plan.attempts=1;plan.active_since=None;plan.active_generation=None;
            switch.recovery=Some(plan);
            {let mut gate=shared.output.lock().unwrap();gate.latest_request=1;gate.stopped=stopped;}
            let (race,_)=candidate(0,true);
            switch.finish(OutputRequest{generation:0,request:None,device:None,recovery:true},Ok(race),&shared,&event);
            assert!(switch.recovery.as_ref().unwrap().not_before.is_none());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn w52_lost_output_proposal_keeps_confirmed_old_plan_without_resetting_attempts() {
        let shared=rearm_fixture();
        let (tx,rx)=mpsc::channel();
        let event:OnEvent=Box::new(move|e|{let _=tx.send(e);});
        let mut switch=OutputSwitch{recovers_output:true,..Default::default()};
        let (first,live)=candidate(0,false);
        switch.finish(OutputRequest{generation:0,request:None,device:None,recovery:false},
            Ok(first),&shared,&event);
        switch.recovery.as_mut().unwrap().attempts=1; // already spent on prior brief activation
        {
            let mut gate=shared.output.lock().unwrap();gate.latest_request=1;gate.pending_selection=Some(1);
        }
        switch.enqueue(OutputRequest{generation:1,request:Some(31),device:None,recovery:false},&event);
        switch.transport_lost(&shared);
        assert!(live.load(Ordering::Acquire));
        assert_eq!(shared.output.lock().unwrap().active_generation(),Some(0));
        assert_eq!(switch.recovery.as_ref().unwrap().generation,2);
        assert_eq!(switch.recovery.as_ref().unwrap().attempts,1);
        shared.output.lock().unwrap().media_online=true; // Back
        let pending=switch.pending.take().unwrap();
        let (late,_)=candidate(1,false);
        switch.finish(pending,Ok(late),&shared,&event);
        assert!(matches!(rx.try_recv(),Ok(EngineEvent::OutputDeviceApplied{request:31,result:Err(_),..})));
        assert_eq!(shared.output.lock().unwrap().active_generation(),Some(0));
        live.store(false,Ordering::Release);
        switch.retire_if_invalid(&shared,&event);
        assert!(matches!(rx.try_recv(),Ok(EngineEvent::NoSpeakers(_))));
        let plan=switch.recovery.as_mut().unwrap();
        let due=plan.not_before.unwrap();
        let retry=plan.reserve(&mut shared.output.lock().unwrap(),due).unwrap();
        assert_eq!(retry.generation,3);
        assert_eq!(plan.attempts,2);
    }

    #[test]
    fn w52_lost_back_retires_pending_devices_and_only_fresh_preference_grant_can_open() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let old=proof_context(100);
        let (e,f,events)=engine_bound(EngineConfig{input:Some("mic-A".into()),
            output:Some("speaker-A".into()),..Default::default()},Some(old.call));
        wait_for(|| w17_active(&e)==Some(0));
        f.input_serial.store(77,Ordering::SeqCst);
        assert!(e.grant_microphone_with_preference(old,Some("mic-A")));
        e.set_transmit(true);e.set_muted(false);
        assert_eq!(next_opened(&events).route.id,"mic-A");
        f.block_input_resolve.store(true,Ordering::SeqCst);
        e.set_input_device_scoped(501,Some("mic-B".into()));
        wait_for(||f.resolve_entered.load(Ordering::SeqCst));
        e.set_output_device_scoped(502,Some("old-output".into()));
        wait_for(||f.old_output_entered.load(Ordering::SeqCst));
        f.events.lock().unwrap().extend([LinkEvent::Lost,LinkEvent::Back]);
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::MediaBack=>break,
                EngineEvent::InputDeviceApplied{request:501,result:Ok(_),..}
                | EngineEvent::OutputDeviceApplied{request:502,result:Ok(_),..}=>panic!("uncommitted candidate applied"),
                _=>{}
            }
        }
        f.release_input_resolve.store(true,Ordering::SeqCst);
        f.release_old_output.store(true,Ordering::SeqCst);
        let mut input_retired=false;let mut output_retired=false;
        while !input_retired || !output_retired {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::InputDeviceApplied{request:501,result:Err(_),..}=>input_retired=true,
                EngineEvent::OutputDeviceApplied{request:502,result:Err(_),..}=>output_retired=true,
                EngineEvent::InputDeviceApplied{request:501,result:Ok(_),..}
                | EngineEvent::OutputDeviceApplied{request:502,result:Ok(_),..}=>panic!("late selection installed"),
                _=>{}
            }
        }
        assert_eq!(e.shared.gate.lock().unwrap().input.as_deref(),Some("mic-A"));
        assert_eq!(e.with_active_output(|_,route|route.id.clone()),Some("speaker-A".into()));
        assert_eq!(w17_sample_output(&f,1),[0.0;FRAME]);
        assert!(!e.grant_microphone_with_preference(old,Some("mic-A")));
        let fresh=proof_context(101);
        assert!(!e.grant_microphone_with_preference(fresh,Some("mic-B")));
        e.set_transmit(true);e.set_muted(false);
        inject(&f,0);settle();
        assert_eq!(f.opens.load(Ordering::SeqCst),1);
        assert_eq!(f.wire.load(Ordering::SeqCst),0);
        assert!(e.grant_microphone_with_preference(fresh,Some("mic-A")));
        e.set_transmit(true);e.set_muted(false);
        let reopened=next_opened(&events);
        assert_eq!(reopened.route.id,"mic-A");
        assert_ne!(reopened.context,old);
        e.set_input_device_scoped(503,Some("mic-B".into()));
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                EngineEvent::InputDeviceApplied{request:503,result:Ok(Some(route)),..}=>{assert_eq!(route.id,"mic-B");break;}
                EngineEvent::InputDeviceApplied{request:503,..}=>panic!("fresh explicit choice failed"),
                _=>{}
            }
        }
        let renewed=proof_context(102);
        // A delayed client still holding the old committed preference must
        // not open the B which was physically selected in the meantime.
        assert!(!e.grant_microphone_with_preference(renewed,Some("mic-A")));
        assert!(e.grant_microphone_with_preference(renewed,Some("mic-B")));
        e.set_transmit(true);e.set_muted(false);
        assert_eq!(next_opened(&events).route.id,"mic-B");
    }

    fn fake_output_route()->DeviceRoute { DeviceRoute { id:"fake".into(), serial:81, instance:7 } }

    fn fake_retirement()->(Arc<AtomicBool>,OutputRetirement){
        let live=Arc::new(AtomicBool::new(true));
        let signal=live.clone();
        (live,OutputRetirement::new(move||signal.store(false,Ordering::Release)))
    }

    #[test]
    fn w31_output_gate_exact_generation_candidate_and_repeated_retirement(){
        let mut gate=OutputGate::default();
        let (a,ha)=fake_retirement();
        let (b,hb)=fake_retirement();
        let (wrong,hw)=fake_retirement();
        assert!(gate.activate(0,None,fake_output_route(),ha.clone()));
        gate.latest_request=2;
        assert!(!gate.activate(1,None,fake_output_route(),hw.clone()));
        assert!(wrong.load(Ordering::Acquire)&&a.load(Ordering::Acquire));
        assert!(gate.activate(2,None,fake_output_route(),hb));
        assert!(!a.load(Ordering::Acquire)&&b.load(Ordering::Acquire));
        assert!(!gate.retire_generation(0));
        ha.retire();
        assert!(b.load(Ordering::Acquire),"old retirement must not close new pipe");
        gate.stop();
        gate.stop();
        assert!(!b.load(Ordering::Acquire));
        assert_eq!(gate.active_generation(),None);
        gate.latest_request=3;
        assert!(!gate.activate(3,None,fake_output_route(),hw));
    }

    #[test]
    fn w51_output_readback_and_policy_cut_use_exact_live_handle_even_without_worker_poll() {
        let config = EngineConfig::default();
        let shared = Arc::new(Shared {
            gate: Mutex::new(Gate::new(&config)),
            receive: Mutex::new(ReceivePolicy { scope: None, version: 0, receive_epochs: HashMap::new(), members: Vec::new(),
                output_ready: false, mix: Mixer::new(1.0) }),
            output: Mutex::new(OutputGate::default()),
            retired: AtomicBool::new(false), life: Mutex::default(),
        });
        let live = Arc::new(AtomicBool::new(true));
        let observed = live.clone();
        let retiring = live.clone();
        let cuts = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counted = cuts.clone();
        let handle = OutputRetirement::with_frame_control(
            move || retiring.store(false, Ordering::Release),
            move || observed.load(Ordering::Acquire),
            move || { counted.fetch_add(1, Ordering::AcqRel); },
        );
        {
            let mut gate = shared.output.lock().unwrap();
            gate.media_online = true;
            assert!(gate.activate(0, None, fake_output_route(), handle));
            shared.receive.lock().unwrap().activate_output();
        }
        let (control, _controls) = mpsc::channel();
        let e = Engine { shared: shared.clone(), control, transitions: Mutex::new(()), thread: None };
        // No worker/device is running; a cached route is all that would
        // previously have been visible after an asynchronous backend loss.
        assert!(e.with_active_output(|_, _| ()).is_some());
        e.set_deaf(true);
        assert_eq!(cuts.load(Ordering::Acquire), 1);
        e.set_deaf(true);
        assert_eq!(cuts.load(Ordering::Acquire), 1);
        e.set_deaf(false);
        e.set_output_gain(0.0);
        assert_eq!(cuts.load(Ordering::Acquire), 3);
        e.set_output_gain(1.0);
        e.set_speakers(vec![7]);
        e.set_person_muted(7, true);
        assert_eq!(cuts.load(Ordering::Acquire), 6);
        live.store(false, Ordering::Release);
        assert_eq!(shared.output.lock().unwrap().active_generation(), Some(0));
        assert!(e.with_active_output(|_, _| ()).is_none());
        let mut out = [1.0; FRAME];
        let mut pull = speaker_pull(shared.clone(), 0);
        pull(&mut out);
        assert_eq!(out, [0.0; FRAME]);
    }

    #[test]
    fn m27e_audible_old_call_retires_before_same_ssrc_successor_output() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let config = EngineConfig::default();
        let friend = proof_context(1).call;
        let group = ptt::PadCall { target: ptt::PadTarget::Room { group: 12, room: 13 }, ..friend };
        let packet = w40_numeric_packet();

        for call in [friend, group] {
            let member = ReceiveMember { who: 42, revision: 1, ssrc: 7, gain: 1.0, muted: false };
            let make = |scope| {
                let shared = Arc::new(Shared {
                    gate: Mutex::new(Gate::new(&config)),
                    receive: Mutex::new(ReceivePolicy { scope: Some(scope), version: 0,
                        receive_epochs: HashMap::new(), members: Vec::new(), output_ready: false,
                        mix: Mixer::new(1.0) }),
                    output: Mutex::new(OutputGate::default()),
                    retired: AtomicBool::new(false), life: Mutex::default(),
                });
                let (live, handle) = fake_retirement();
                {
                    let mut output = shared.output.lock().unwrap();
                    output.media_online = true;
                    assert!(output.activate(0, None, fake_output_route(), handle));
                    let mut rx = shared.receive.lock().unwrap();
                    assert!(rx.replace(vec![member]));
                    rx.activate_output();
                }
                let pull = speaker_pull(shared.clone(), 0);
                (shared, live, pull)
            };
            let (old, old_live, mut old_pull) = make(call);
            let old_version = {
                let mut rx = old.receive.lock().unwrap();
                let version = rx.version;
                for seq in 900..906 { assert!(rx.receive(version, member.ssrc, seq, &packet)); }
                version
            };
            let mut out = [0.0; FRAME];
            let mut heard_old = false;
            for _ in 0..3 {
                old_pull(&mut out);
                heard_old |= rms(&out) > 0.001;
            }
            assert!(heard_old, "old output must actually have played before leave");
            old.retire(); // no worker/drop or hardware needed to seal output
            assert!(!old_live.load(Ordering::Acquire));
            {
                let mut rx = old.receive.lock().unwrap();
                assert!(rx.members.is_empty());
                assert!(!rx.receive(old_version, member.ssrc, 906, &packet));
            }

            // A new call may reuse both the device generation and raw SSRC.
            // Its actual callback cannot consume the old queue. Keep the old
            // callback alive and interleave its late release with fresh PCM.
            let successor = ptt::PadCall { generation: call.generation + 1, ..call };
            let (fresh, fresh_live, mut fresh_pull) = make(successor);
            fresh_pull(&mut out);
            assert_eq!(out, [0.0; FRAME]);
            old_pull(&mut out);
            assert_eq!(out, [0.0; FRAME]);
            {
                let mut rx = fresh.receive.lock().unwrap();
                let version = rx.version;
                for seq in 1..7 { assert!(rx.receive(version, member.ssrc, seq, &packet)); }
            }
            old.retire();
            assert!(fresh_live.load(Ordering::Acquire));
            let mut heard_new = false;
            for _ in 0..3 {
                old_pull(&mut out);
                assert_eq!(out, [0.0; FRAME]);
                fresh_pull(&mut out);
                heard_new |= rms(&out) > 0.001;
            }
            assert!(heard_new, "fresh low sequence frames must remain audible");
            fresh.retire();
            assert!(!fresh_live.load(Ordering::Acquire));
        }
    }

    // Keep the prepared native result alive without letting the media worker
    // publish or destroy it. These races require no audio, clock sleeps, or I/O.
    fn m43h_open_output(shared: &Arc<Shared>, fake: &Arc<FakeState>, generation: u64,
        ticket: u64, name: &str) -> OpeningOutput {
        let request = OutputRequest { generation, request: Some(ticket),
            device: Some(name.to_owned()), recovery: false };
        OpeningOutput::begin(request, None, Arc::new(FakeAudio(fake.clone())), shared.clone())
            .ok().expect("fixture opener admitted")
    }

    #[test]
    fn m43h_leave_seals_native_candidate_before_poll_and_rejects_late_pull() {
        let shared = Arc::new(rearm_fixture());
        let fake = Arc::new(FakeState::default());
        let opening = m43h_open_output(&shared, &fake, 0, 50, "fixture-half-open");
        let held = opening.result.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        let live = fake.output_lives.lock().unwrap()[0].clone();
        assert!(live.load(Ordering::Acquire));
        assert_eq!(shared.output.lock().unwrap().active_generation(), None);
        shared.retire();
        assert!(!live.load(Ordering::Acquire), "leave may not wait for actor poll or native Drop");
        assert!(opening.preparation.cancelled.load(Ordering::Acquire));
        let mut pcm = [1.0; FRAME];
        fake.pulls.lock().unwrap()[0](&mut pcm);
        assert_eq!(pcm, [0.0; FRAME]);
        assert!(!shared.output.lock().unwrap().activate(0, Some(50), held.route.clone(), held.retirement.clone()));
        shared.retire();
    }

    #[test]
    fn m43h_successful_handoff_survives_failed_and_superseded_proposals() {
        let shared = Arc::new(rearm_fixture());
        let fake = Arc::new(FakeState::default());
        let (send, receipts) = mpsc::channel();
        let report: OnEvent = Box::new(move |event| { let _ = send.send(event); });
        let mut switch = OutputSwitch::default();
        // Model an already-admitted input side using its actual native
        // retirement bridge. A speaker failure/cancel must not cut that grant,
        // and whole-call exit must seal both sides without waiting on Drop.
        let (input_live, handle) = fake_retirement();
        let input = Arc::new(InputRetirement {
            armed: Arc::new(AtomicBool::new(true)), native: Some(handle),
        });
        shared.life.lock().unwrap().stream = Some(Arc::downgrade(&input));
        let mut good = m43h_open_output(&shared, &fake, 0, 70, "fixture-current");
        let ok = good.result.recv_timeout(Duration::from_secs(2)).unwrap();
        switch.finish(good.request.take().unwrap(), ok, &shared, &report);
        drop(good);
        assert!(matches!(receipts.try_recv(), Ok(EngineEvent::OutputDeviceApplied {
            request: 70, result: Ok(Some(_)), .. })));
        let current = fake.output_lives.lock().unwrap()[0].clone();
        assert!(current.load(Ordering::Acquire), "successful ownership transfer must stay live");

        let gen1 = shared.output.lock().unwrap().select().unwrap();
        let mut failed = m43h_open_output(&shared, &fake, gen1, 71, "blocked-candidate");
        let error = failed.result.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(error.is_err());
        // FakeStream::drop does not seal this flag: this detects explicit
        // cleanup on failed second-stage identity confirmation.
        assert!(!fake.output_lives.lock().unwrap()[1].load(Ordering::Acquire));
        switch.finish(failed.request.take().unwrap(), error, &shared, &report);
        drop(failed);
        assert!(matches!(receipts.try_recv(), Ok(EngineEvent::OutputDeviceApplied {
            request: 71, result: Err(_), .. })));

        let gen2 = shared.output.lock().unwrap().select().unwrap();
        let mut late = m43h_open_output(&shared, &fake, gen2, 72, "fixture-pending");
        let held = late.result.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(held.is_ok());
        let gen3 = shared.output.lock().unwrap().select().unwrap();
        assert_ne!(gen2, gen3);
        assert!(!fake.output_lives.lock().unwrap()[2].load(Ordering::Acquire));
        assert!(current.load(Ordering::Acquire));
        switch.finish(late.request.take().unwrap(), held, &shared, &report);
        drop(late);
        assert!(matches!(receipts.try_recv(), Ok(EngineEvent::OutputDeviceApplied {
            request: 72, result: Err(ref e), .. }) if e == "speaker selection superseded"));
        assert!(receipts.try_recv().is_err(), "no spurious failure for the active device or successor");
        assert_eq!(shared.output.lock().unwrap().active_generation(), Some(0));
        assert!(input.armed.load(Ordering::Acquire) && input_live.load(Ordering::Acquire));
        shared.retire();
        assert!(!current.load(Ordering::Acquire));
        assert!(!input.armed.load(Ordering::Acquire) && !input_live.load(Ordering::Acquire));
    }

    #[test]
    fn m43h_cancellation_before_backend_return_retires_the_late_native_handle() {
        let shared = Arc::new(rearm_fixture());
        let fake = Arc::new(FakeState::default());
        let opening = m43h_open_output(&shared, &fake, 0, 85, "old-output");
        wait_for(|| fake.old_output_entered.load(Ordering::Acquire));
        // This fake deliberately ignores cancellation inside its open. Do not
        // block the caller on that backend or treat its late success as current.
        shared.retire();
        assert!(opening.preparation.cancelled.load(Ordering::Acquire));
        fake.release_old_output.store(true, Ordering::Release);
        assert!(opening.result.recv_timeout(Duration::from_secs(2)).unwrap().is_err());
        assert!(!fake.output_lives.lock().unwrap()[0].load(Ordering::Acquire));
        assert_eq!(shared.output.lock().unwrap().active_generation(), None);
    }

    #[test]
    fn w31_shared_retire_seals_output_before_any_worker_or_stream_drop(){
        let config=EngineConfig::default();
        let call=proof_context(1).call;
        let shared=Arc::new(Shared{
            gate:Mutex::new(Gate::new(&config)),
            receive:Mutex::new(ReceivePolicy{scope:Some(call),version:0,receive_epochs:HashMap::new(),members:Vec::new(),output_ready:false,mix:Mixer::new(1.0)}),
            output:Mutex::new(OutputGate::default()),retired:AtomicBool::new(false),life:Mutex::default(),
        });
        let (live,handle)=fake_retirement();
        assert!(shared.output.lock().unwrap().activate(0,None,fake_output_route(),handle));
        shared.receive.lock().unwrap().replace(vec![ReceiveMember{who:42,revision:1,ssrc:7,gain:1.0,muted:false}]);
        let mut pull=speaker_pull(shared.clone(),0);
        // Nothing is running except this fixture. A returned callback frame
        // cannot be protected by a later worker or stream destructor.
        let mut out=[1.0;FRAME];pull(&mut out);
        assert!(live.load(Ordering::Acquire));
        shared.retire();
        assert!(!live.load(Ordering::Acquire));
        assert_eq!(shared.output.lock().unwrap().active_generation(),None);
        assert!(shared.receive.lock().unwrap().members.is_empty());
        shared.retire();
        out.fill(1.0);pull(&mut out);
        assert_eq!(out,[0.0;FRAME]);
    }

    #[test]
    fn w31_scoped_talking_tracks_full_roster_same_ssrc_new_speaker_and_me(){
        let mut rx=ReceivePolicy{scope:Some(proof_context(1).call),version:0,receive_epochs:HashMap::new(),members:Vec::new(),output_ready:true,mix:Mixer::new(1.0)};
        let stamp = |rx: &ReceivePolicy| TalkingGeneration {
            capture_generation: 1, key_epoch: 0, receive_revision: rx.version, capture_live: true,
        };
        let start = Instant::now();
        assert_eq!(rx.talking_event_at(false, stamp(&rx), start),EngineEvent::TalkingScoped{
            generation:stamp(&rx),roster:vec![],active:vec![],me:false});
        let a=ReceiveMember{who:11,revision:1,ssrc:7,gain:1.0,muted:false};
        let b=ReceiveMember{who:22,revision:2,ssrc:8,gain:1.0,muted:false};
        rx.replace(vec![b,a]);
        let first=rx.talking_snapshot(vec![7,99],true,stamp(&rx));
        assert_eq!(first,EngineEvent::TalkingScoped{
            generation:stamp(&rx),roster:vec![(11,1,7),(22,2,8)],active:vec![(11,1,7)],me:true});
        // Reorder alone is not a new publication; same SSRC/new identity is.
        rx.replace(vec![a,b]);
        assert_eq!(rx.talking_snapshot(vec![7],true,stamp(&rx)),first);
        let old_version=rx.version;
        let new=ReceiveMember{who:33,revision:3,..a};
        rx.replace(vec![new,b]);
        assert!(!rx.receive(old_version,7,1,&[]));
        assert_eq!(rx.talking_event_at(false,stamp(&rx),start),EngineEvent::TalkingScoped{
            generation:stamp(&rx),roster:vec![(33,3,7),(22,2,8)],active:vec![],me:false});
        // Only numeric synthetic frames exercise the actual new mixer
        // publication, not a service or physical microphone/speaker.
        let version=rx.version;
        let mut enc=Encoder::new().unwrap();
        for seq in 0..8{
            let mut packet=[0;500];
            let n=enc.encode(&synthetic_speech(seq),&mut packet).unwrap();
            assert!(rx.receive(version,7,seq as u64,&packet[..n]));
        }
        let played_at = Instant::now();
        for _ in 0..6 { rx.mix.pull_at(&mut [0.0; FRAME], played_at); }
        let next = rx.talking_event_at(false, stamp(&rx), played_at);
        assert_eq!(next,EngineEvent::TalkingScoped{
            generation:stamp(&rx),roster:vec![(33,3,7),(22,2,8)],active:vec![(33,3,7)],me:false});
        assert_ne!(first,next);
        let deadline = played_at + TALKING_HOLD;
        assert_eq!(rx.talking_event_at(true, stamp(&rx), deadline - Duration::from_millis(1)),
            EngineEvent::TalkingScoped{
                generation:stamp(&rx),roster:vec![(33,3,7),(22,2,8)],active:vec![(33,3,7)],me:true});
        // No callback at the deadline. Keep the same roster and local bit.
        assert_eq!(rx.talking_event_at(true, stamp(&rx), deadline), EngineEvent::TalkingScoped{
            generation:stamp(&rx),roster:vec![(33,3,7),(22,2,8)],active:vec![],me:true});
        // Reusing an audible SSRC before that deadline cannot inherit the light.
        rx.replace(vec![a,b]);
        assert_eq!(rx.talking_event_at(false, stamp(&rx), played_at), EngineEvent::TalkingScoped{
            generation:stamp(&rx),roster:vec![(11,1,7),(22,2,8)],active:vec![],me:false});
        rx.replace(Vec::new());
        assert_eq!(rx.talking_event_at(false, stamp(&rx), played_at),EngineEvent::TalkingScoped{
            generation:stamp(&rx),roster:vec![],active:vec![],me:false});
        rx.scope=None;
        assert_eq!(rx.talking_snapshot(vec![7],true,stamp(&rx)),EngineEvent::Talking(vec![ME,7]));
    }

    #[test]
    fn w46_talking_stamp_rejects_old_capture_key_and_receive_generations() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let context = proof_context(1);
        let call = context.call;
        let (e, f, events) = engine_bound(
            EngineConfig { push_to_talk: Some("F20".into()), ..Default::default() }, Some(call));
        wait_for(|| e.with_active_output(|_, _| ()).is_some());
        e.set_receive_members(call, vec![ReceiveMember { who: 11, revision: 1, ssrc: 7, gain: 1.0, muted: false }]);
        let sample = || e.shared.with_talking_generation(|stamp, _, _| stamp).unwrap();
        let before_deaf = sample();
        assert_eq!(e.with_current_talking(call, before_deaf, |s| s), Some(before_deaf));
        e.set_deaf(true);
        e.set_deaf(false);
        let after_deaf = sample();
        assert_ne!(before_deaf.receive_revision, after_deaf.receive_revision);
        assert_eq!(e.with_current_talking(call, before_deaf, |_| ()), None);
        assert_eq!(e.with_current_talking(call, after_deaf, |_| ()), Some(()));

        f.input_serial.store(77, Ordering::SeqCst);
        authorize_proof(&e, context);
        ptt::set_key("F20", true);
        next_opened(&events);
        let first = sample();
        assert!(first.capture_live);
        assert_eq!(e.with_current_talking(call, after_deaf, |_| ()), None);
        assert_eq!(e.with_current_talking(call, first, |_| ()), Some(()));
        ptt::set_key("F20", false);
        assert_eq!(e.with_current_talking(call, first, |_| ()), None);
        ptt::set_key("F20", true);
        next_opened(&events);
        let pressed_again = sample();
        assert!(pressed_again.capture_live);
        assert_ne!(pressed_again.key_epoch, first.key_epoch);
        assert_eq!(e.with_current_talking(call, first, |_| ()), None);
        assert_eq!(e.with_current_talking(call, pressed_again, |_| ()), Some(()));

        f.input_actual_serial.store(78, Ordering::SeqCst);
        // The matching capture route is no longer live even if the worker's
        // fault notification has not reached the actor yet.
        assert_eq!(e.with_current_talking(call, pressed_again, |_| ()), None);
        e.revoke_microphone();
        let after_loss = sample();
        assert!(!after_loss.capture_live);
        assert_eq!(e.with_current_talking(call, after_loss, |_| ()), Some(()));
        // A renewed explicit grant may use the very same call and route,
        // but activity from before device loss must never light that grant.
        f.input_actual_serial.store(77, Ordering::SeqCst);
        authorize_proof(&e, InputCaptureContext { capture_revision: context.capture_revision + 1, ..context });
        ptt::set_key("F20", true);
        next_opened(&events);
        let regranted = sample();
        assert!(regranted.capture_live);
        assert_ne!(regranted.capture_generation, pressed_again.capture_generation);
        assert_eq!(e.with_current_talking(call, pressed_again, |_| ()), None);
        assert_eq!(e.with_current_talking(call, regranted, |_| ()), Some(()));
    }

    #[test]
    fn m46v_same_room_rejoin_ignores_queued_talk_silence_and_mute_from_old_call() {
        let _serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let call = ptt::PadCall {
            target: ptt::PadTarget::Room { group: 10, room: 20 },
            ..proof_context(1).call
        };
        let next = ptt::PadCall { generation: call.generation + 1, ..call };
        let member = ReceiveMember { who: 42, revision: 1, ssrc: 7, gain: 1.0, muted: false };
        let muted = ReceiveMember { muted: true, ..member };
        let packet = w40_numeric_packet();
        let sample = |e: &Engine, at: Instant| {
            e.shared.with_talking_generation(|generation, rx, _| {
                let EngineEvent::TalkingScoped { roster, active, me, .. } =
                    rx.talking_event_at(false, generation, at) else { panic!("expected scoped sample") };
                assert_eq!(roster, [(member.who, member.revision, member.ssrc)]);
                assert!(!me);
                (generation, !active.is_empty())
            }).unwrap()
        };
        // Real local mixer and dated activity: no microphone, socket or system output.
        let speak = |e: &Engine, at: Instant| {
            let mut rx = e.shared.receive.lock().unwrap();
            let revision = rx.version;
            for seq in 1..9 { assert!(rx.receive(revision, member.ssrc, seq, &packet)); }
            for _ in 0..6 { rx.mix.pull_at(&mut [0.0; FRAME], at); }
        };
        let (old, old_backend, _) = engine_bound(EngineConfig::default(), Some(call));
        wait_for(|| w17_active(&old) == Some(0));
        assert!(old.set_receive_members(call, vec![member]));
        let at = Instant::now();
        let quiet = sample(&old, at);
        speak(&old, at);
        let active = sample(&old, at);
        assert!(!quiet.1 && active.1);
        old.retire_call();
        let (current, backend, _) = engine_bound(EngineConfig::default(), Some(next));
        wait_for(|| w17_active(&current) == Some(0));
        assert!(current.set_receive_members(next, vec![member]));
        let at = Instant::now();
        let fresh_quiet = sample(&current, at);
        assert_eq!(quiet, fresh_quiet, "identical counters, roster and levels are not call identity");

        let mut visible = false;
        assert!(old.with_current_talking(call, active.0, |_| visible = active.1).is_none());
        assert!(current.with_current_talking(call, active.0, |_| visible = active.1).is_none());
        assert!(!visible, "a retired positive cannot light the new quiet room");
        assert!(!current.set_receive_members(call, vec![muted]));
        assert!(current.shared.receive.lock().unwrap().has_member_controls(member));

        speak(&current, at);
        let fresh_active = sample(&current, at);
        assert!(fresh_active.1);
        assert!(current.with_current_talking(next, fresh_active.0, |_| visible = fresh_active.1).is_some());
        assert!(current.with_current_talking(call, quiet.0, |_| visible = quiet.1).is_none());
        assert!(visible, "a delayed empty snapshot cannot extinguish new speech");
        assert!(current.set_receive_members(next, vec![muted]));
        assert!(!current.set_receive_members(call, vec![member]));
        assert!(current.shared.receive.lock().unwrap().has_member_controls(muted));
        let fresh_muted = sample(&current, at);
        assert!(!fresh_muted.1 && current.with_current_talking(next, fresh_active.0, |_| ()).is_none());
        assert!(current.with_current_talking(next, fresh_muted.0, |_| visible = fresh_muted.1).is_some());
        assert!(!visible);
        assert!(current.set_receive_members(next, vec![member]));
        assert_eq!(old_backend.opens.load(Ordering::SeqCst), 0);
        assert_eq!(backend.opens.load(Ordering::SeqCst), 0);
    }


    #[test]
    fn voice_v7_roster_both_ways() {
        let mut r=Roster::default();r.set([(10,111),(20,222)]);
        assert_eq!(r.ssrcs(),vec![10,20]);assert_eq!(r.account(20),Some(222));assert_eq!(r.ssrc_of(111),Some(10));
        r.set([(30,333)]);assert_eq!(r.account(10),None);
    }
}
