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

use crate::audio::{Backend, DeviceRoute, Stream, System};
use crate::codec::{Encoder, FRAME};
use crate::link::{Link, LinkEvent};
use crate::mix::Mixer;
use crate::ptt;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender as ControlSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const LOST_TIMEOUT: Duration = Duration::from_secs(15);
const TALKING_LEVEL: f32 = 0.012;
const TALKING_HOLD: u32 = 15;
const QUEUE_FRAMES: usize = 2;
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
    OutputDeviceApplied { request: u64, selection: Option<String>, result: Result<Option<DeviceRoute>, String> },
    NoMic(String),
    NoSpeakers(String),
    Talking(Vec<u32>),
    Failed(String),
}
/// Must post events without synchronously calling back into Engine control methods.
pub type OnEvent = Box<dyn Fn(EngineEvent) + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Permit {
    generation: u64,
    key_epoch: u64,
}

struct Gate {
    stop: bool,
    consent: bool,
    pad_scope:Option<ptt::PadCall>,
    joined: bool,
    connected: bool,
    muted: bool,
    generation: u64,
    key: Option<String>,
    input: Option<String>,
    input_route: Option<DeviceRoute>,
    input_checked: bool,
}
impl Gate {
    fn new(config: &EngineConfig) -> Self {
        Self { stop: false, consent: false, pad_scope:None, joined: false, connected: false,
            muted: config.muted, generation: 1, key: config.push_to_talk.clone(), input: config.input.clone(),
            input_route: None, input_checked: false }
    }
    fn cut(&mut self) { self.generation = self.generation.wrapping_add(1); }
    fn permit(&self, key: ptt::KeyState) -> Option<Permit> {
        let binding_ok = !self.key.as_deref().is_some_and(|k|ptt::PAD_KEYS.contains(&k))
            || (self.pad_scope.is_some() && key.pad_call==self.pad_scope);
        (binding_ok && !self.stop && self.consent && self.joined && self.connected && !self.muted && key.down)
            .then_some(Permit { generation: self.generation, key_epoch: key.epoch })
    }
    fn current(&self) -> Option<Permit> {
        ptt::with_key(self.key.as_deref(), |key| self.permit(key))
    }
    fn revoke(&mut self) {
        self.consent = false;
        self.pad_scope=None;
        self.joined = false;
        self.muted = true;
        self.cut();
    }
}

enum Control {
    Speakers(Vec<u32>),
    InputGain(f32),
    PersonGain(u32, f32),
    PersonMute(u32, bool),
    Input { request: Option<u64>, device: Option<String> },
    Output { generation: u64, request: Option<u64>, device: Option<String> },
    Barrier(ControlSender<()>),
}

struct Shared {
    gate: Mutex<Gate>,
    mixer: Mutex<Mixer>,
    output_generation: AtomicU64,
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
    fn start_transport(transport: Box<dyn Transport>, config: EngineConfig, backend: Box<dyn Backend>, on_event: OnEvent) -> Self {
        ptt::reset();
        let mut mixer = Mixer::new(config.output_gain);
        mixer.set_deaf(config.deaf);
        let shared = Arc::new(Shared { gate: Mutex::new(Gate::new(&config)), mixer: Mutex::new(mixer), output_generation: AtomicU64::new(1) });
        let (control, controls) = mpsc::channel();
        let state = Arc::clone(&shared);
        let thread = std::thread::Builder::new().name("voice".into())
            .spawn(move || run(transport, config, backend, state, controls, on_event))
            .expect("starting voice worker");
        Self { shared, control, transitions: Mutex::new(()), thread: Some(thread) }
    }

    // Must hold transitions for policy/queue ordering. Closing methods do not
    // return until the worker has destroyed the old Stream and PCM/codec queue,
    // purged V5 or closed it. A dead worker disconnects the acknowledgement.
    fn barrier(&self) {
        let (ack, receiver) = mpsc::channel();
        if self.control.send(Control::Barrier(ack)).is_ok() { let _ = receiver.recv(); }
    }

    /// Only after V1/V3 validated a fresh explicit user grant for THIS engine's
    /// current account, call target and generation. Never call from prefs,
    /// device enumeration, an unscoped unmute, or a transport callback.
    pub fn grant_microphone(&self) {self.grant_for(None);}
    /// Called by the same actor ONLY after checking its real capture ticket,
    /// exact call and consent. Generic grants do not admit physical-pad input.
    pub fn grant_microphone_scoped(&self,call:ptt::PadCall) {
        if !call.valid(){self.revoke_microphone();return;}
        self.grant_for(Some(call));
    }
    fn grant_for(&self,scope:Option<ptt::PadCall>) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
        if !gate.stop && (!gate.consent || gate.pad_scope!=scope) {
            gate.pad_scope=scope;
            gate.consent = true;
            gate.cut();
            ptt::reset();
        }
    }

    /// Stop now, including the physical input and any previously queued audio.
    /// A new explicit grant, join, and unmute are needed before reopening.
    pub fn revoke_microphone(&self) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            gate.revoke();
            ptt::reset();
        }
        self.barrier();
    }

    /// Join permission is NOT microphone consent.
    pub fn set_transmit(&self, on: bool) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if on && !gate.stop {
                if !gate.joined { gate.joined = true; gate.cut(); ptt::reset(); }
            } else if !on {
                gate.revoke();
                ptt::reset();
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
                gate.muted = muted; gate.cut(); ptt::reset();
            }
        }
        if muted { self.barrier(); }
    }
    pub fn set_deaf(&self, deaf: bool) { self.shared.mixer.lock().unwrap_or_else(|p| p.into_inner()).set_deaf(deaf); }
    pub fn set_output_gain(&self, gain: f32) { self.shared.mixer.lock().unwrap_or_else(|p| p.into_inner()).set_master(finite_gain(gain)); }
    /// Keep mixer changes ordered with the current roster; mute preserves gain.
    pub fn set_person_gain(&self, ssrc: u32, gain: f32) { let _ = self.control.send(Control::PersonGain(ssrc, finite_gain(gain))); }
    pub fn set_person_muted(&self, ssrc: u32, muted: bool) { let _ = self.control.send(Control::PersonMute(ssrc, muted)); }
    pub fn set_input_gain(&self, gain: f32) { let _ = self.control.send(Control::InputGain(finite_gain(gain))); }
    pub fn set_speakers(&self, list: Vec<u32>) { let _ = self.control.send(Control::Speakers(list)); }
    pub fn set_push_to_talk(&self, key: Option<String>) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if gate.key == key { return; }
            gate.key = key; gate.cut(); ptt::reset();
        }
        self.barrier();
    }
    pub fn set_input_device(&self, device: Option<String>) { self.select_input(None, device); }

    /// Retire capture and egress before resolving any new device. The tagged
    /// receipt proves a current selection, never microphone authorization.
    pub fn set_input_device_scoped(&self, request: u64, device: Option<String>) { self.select_input(Some(request), device); }

    fn select_input(&self, request: Option<u64>, device: Option<String>) {
        let _serial = self.transitions.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            gate.revoke();
            ptt::reset();
        }
        self.barrier();
        if self.control.send(Control::Input { request, device }).is_ok() {
            // No new grant can overtake the graph selection result.
            self.barrier();
        }
    }

    pub fn set_output_device(&self, device: Option<String>) { self.select_output(None, device); }
    pub fn set_output_device_scoped(&self, request: u64, device: Option<String>) { self.select_output(Some(request), device); }

    fn select_output(&self, request: Option<u64>, device: Option<String>) {
        let generation = self.shared.output_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let _ = self.control.send(Control::Output { generation, request, device });
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            gate.revoke(); gate.stop = true; ptt::reset();
        }
        // Synchronous destruction, not a detached task with an open microphone.
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}

fn finite_gain(gain: f32) -> f32 { if gain.is_finite() { gain.clamp(0.0, 4.0) } else { 0.0 } }

struct Capture {
    permit: Permit,
    // Drop stream first; the callback's only producer disappears before the queue.
    stream: Box<dyn Stream>,
    frames: Receiver<[f32; FRAME]>,
}
fn open_mic(backend: &dyn Backend, device: Option<&str>, expected: Option<&DeviceRoute>, shared: &Arc<Shared>, permit: Permit) -> Result<Capture, String> {
    let (tx, frames) = mpsc::sync_channel(QUEUE_FRAMES);
    let shared = Arc::clone(shared);
    let stream = backend.open_input_pinned(device, expected, Box::new(move |pcm| {
        // The real-time callback never waits on the network/UI or accepts old
        // generation data. Wrong frame lengths / non-finite samples are dropped.
        let Ok(gate) = shared.gate.try_lock() else { return; };
        if gate.current() != Some(permit) || pcm.len() != FRAME { return; }
        let mut frame = [0f32; FRAME];
        for (dst, v) in frame.iter_mut().zip(pcm) {
            *dst = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
        }
        let _ = tx.try_send(frame);
    }))?;
    Ok(Capture { permit, stream, frames })
}
fn open_speakers(backend: &dyn Backend, device: Option<&str>, shared: &Arc<Shared>, generation: u64) -> Result<Box<dyn Stream>, String> {
    let shared = Arc::clone(shared);
    backend.open_output(device, Box::new(move |out| {
        if shared.output_generation.load(Ordering::Acquire) != generation {
            out.fill(0.0);
            return;
        }
        if let Ok(mut mix) = shared.mixer.try_lock() { mix.pull(out); } else { out.fill(0.0); }
        if shared.output_generation.load(Ordering::Acquire) != generation { out.fill(0.0); }
    }))
}

struct AudioSender {
    encoder: Option<Encoder>,
    seq: u64,
    origin: Instant,
    base_time: u32,
    last_samples: Option<u64>,
    gain: f32,
    talking: u32,
}
impl AudioSender {
    fn new(gain: f32, ssrc: u32) -> Self {
        Self { encoder: None, seq: (ssrc as u64 ^ std::process::id() as u64) & 0x3fff,
            origin: Instant::now(), base_time: ssrc.rotate_left(13), last_samples: None, gain: finite_gain(gain), talking: 0 }
    }
    fn begin(&mut self) -> Result<(), String> { self.encoder = Some(Encoder::new()?); Ok(()) }
    fn clear(&mut self) { self.encoder = None; self.talking = 0; }
    // Called only under the same gate+PTT lock as the transport's bounded step.
    fn frame(&mut self, pcm: &[f32], transport: &mut dyn Transport) -> Result<(), String> {
        let mut out = [0f32; FRAME];
        let mut power = 0.0;
        for (o,s) in out.iter_mut().zip(pcm) {
            *o = (*s * self.gain).clamp(-1.0,1.0);
            power += *o * *o;
        }
        self.talking = if (power / FRAME as f32).sqrt() > TALKING_LEVEL { TALKING_HOLD }
            else { self.talking.saturating_sub(1) };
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
        }
        Ok(())
    }
}

/// Invalidate all three levels before the next transport poll. Never proceed
/// if the transport cannot prove the old media queue was destroyed.
fn clear_capture(capture: &mut Option<Capture>, sender: &mut AudioSender,
    transport_epoch: &mut Option<Permit>, transport: &mut dyn Transport) -> Result<(), String>
{
    drop(capture.take());
    sender.clear();
    if transport_epoch.take().is_some() {
        if let Err(e) = transport.discard_pending() {
            transport.close();
            return Err(e);
        }
    }
    Ok(())
}

fn run(mut transport: Box<dyn Transport>, config: EngineConfig, backend: Box<dyn Backend>,
    shared: Arc<Shared>, controls: Receiver<Control>, on_event: OnEvent)
{
    let mut sender = AudioSender::new(config.input_gain, transport.ssrc());
    let mut capture = None;
    let mut transport_epoch = None;
    let mut speakers = match open_speakers(backend.as_ref(), config.output.as_deref(), &shared, 1) {
        Ok(s) => Some(s),
        Err(e) => { on_event(EngineEvent::NoSpeakers(e)); None }
    };
    let started = Instant::now();
    let mut ever_connected = false;
    let mut lost_at = None;
    let mut talking = Vec::new();
    let mut checked = Instant::now();
    let mut events = Vec::new();
    let mut failure = None;
    let mut barriers = Vec::new();
    let mut roster = Vec::new();

    'worker: loop {
        while let Ok(c) = controls.try_recv() {
            match c {
                Control::Speakers(list) => {
                    transport.expect_speakers(&list);
                    shared.mixer.lock().unwrap_or_else(|p| p.into_inner()).retain(&list);
                    roster = list;
                }
                Control::InputGain(g) => sender.gain = g,
                Control::PersonGain(id, gain) => {
                    if roster.contains(&id) {
                        shared.mixer.lock().unwrap_or_else(|p| p.into_inner()).set_gain(id, gain);
                    }
                }
                Control::PersonMute(id, muted) => {
                    if roster.contains(&id) {
                        shared.mixer.lock().unwrap_or_else(|p| p.into_inner()).set_muted(id, muted);
                    }
                }
                Control::Input { request, device } => {
                    let result = backend.resolve_input(device.as_deref());
                    if let Ok(route) = &result {
                        let mut gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
                        gate.input = device.clone();
                        gate.input_route = route.clone();
                        gate.input_checked = true;
                    }
                    if let Err(error) = &result { on_event(EngineEvent::NoMic(error.clone())); }
                    if let Some(request) = request {
                        on_event(EngineEvent::InputDeviceApplied { request, selection: device, result });
                    }
                }
                Control::Output { generation, request, device } => {
                    let stale = || shared.output_generation.load(Ordering::Acquire) != generation;
                    let result = if stale() {
                        Err("speaker selection superseded".into())
                    } else {
                        drop(speakers.take());
                        match open_speakers(backend.as_ref(), device.as_deref(), &shared, generation) {
                            _ if stale() => Err("speaker selection superseded".into()),
                            Ok(stream) => {
                                let route = stream.route();
                                if request.is_some() && route.is_none() {
                                    let error = "speaker route was not confirmed by the audio service".to_owned();
                                    on_event(EngineEvent::NoSpeakers(error.clone()));
                                    Err(error)
                                } else {
                                    speakers = Some(stream);
                                    Ok(route)
                                }
                            }
                            Err(error) => {
                                on_event(EngineEvent::NoSpeakers(error.clone()));
                                Err(error)
                            }
                        }
                    };
                    if let Some(request) = request {
                        on_event(EngineEvent::OutputDeviceApplied { request, selection: device, result });
                    }
                }
                Control::Barrier(ack) => barriers.push(ack),
            }
        }
        // The mutex excludes concurrent mute/revoke from an actual device open.
        // The callback uses try_lock, so an open/drop that joins it cannot deadlock.
        let mut mic_error = None;
        {
            let mut gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            let permit = gate.current();
            if capture.as_ref().map(|c: &Capture| c.permit) != permit || transport_epoch.is_some_and(|e| Some(e) != permit) {
                if let Err(e) = clear_capture(&mut capture, &mut sender, &mut transport_epoch, transport.as_mut()) {
                    failure = Some(e); break 'worker;
                }
            }
            if gate.stop { break 'worker; }
            // Pin the actual input for the explicit consent even while the
            // PTT key is up. Later presses can't silently adopt a replacement
            // node with the same saved name or a newly assigned default.
            if gate.consent && gate.joined && gate.connected && !gate.input_checked {
                match backend.resolve_input(gate.input.as_deref()) {
                    Ok(route) => { gate.input_route = route; gate.input_checked = true; }
                    Err(error) => { gate.revoke(); ptt::reset(); mic_error = Some(error); }
                }
            }
            if let Some(permit) = gate.current() && capture.is_none() {
                match sender.begin().and_then(|()| open_mic(backend.as_ref(), gate.input.as_deref(), gate.input_route.as_ref(), &shared, permit)) {
                    Ok(stream) => capture = Some(stream),
                    Err(e) => { gate.revoke(); ptt::reset(); sender.clear(); mic_error = Some(e); }
                }
            }
            if let Some(e) = capture.as_ref().and_then(|c| c.stream.failure()) {
                gate.revoke(); ptt::reset();
                if let Err(e) = clear_capture(&mut capture, &mut sender, &mut transport_epoch, transport.as_mut()) {
                    failure = Some(e); break 'worker;
                }
                mic_error = Some(e);
            }
        }
        for ack in barriers.drain(..) { let _ = ack.send(()); }
        if let Some(e) = mic_error { on_event(EngineEvent::NoMic(e)); }
        if let Some(e) = speakers.as_ref().and_then(|s| s.failure()) {
            drop(speakers.take()); on_event(EngineEvent::NoSpeakers(e));
        }

        // The final gate is deliberately checked AGAIN immediately before
        // encoding/egress. A key release/re-press between polls changes the
        // permit. Holding both locks through the bounded V5 step linearizes
        // relative to synchronous mute and focused key-up/reset ingress.
        let step = {
            let gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
            if gate.stop { break 'worker; }
            ptt::with_key(gate.key.as_deref(), |key| {
                let permitted = gate.permit(key);
                if transport_epoch.is_some_and(|e| Some(e) != permitted) {
                    transport.discard_pending()?;
                    transport_epoch = None;
                }
                if let Some(c) = capture.as_ref() && Some(c.permit) == permitted {
                    if let Ok(frame) = c.frames.try_recv() {
                        transport_epoch = permitted;
                        sender.frame(&frame, transport.as_mut())?;
                    }
                }
                transport.step(Duration::from_millis(4), &mut events)
            })
        };
        if let Err(e) = step { failure = Some(e); break; }
        // The offline fixture drives the real capture callback only after the
        // gate and PTT lock from the transport step have been released.
        #[cfg(test)]
        transport.after_step();
        for e in events.drain(..) {
            match e {
                LinkEvent::Connected => {
                    if !ever_connected {
                        shared.gate.lock().unwrap_or_else(|p| p.into_inner()).connected = true;
                        ever_connected = true;
                        lost_at = None;
                        on_event(EngineEvent::Connected);
                    }
                }
                LinkEvent::Audio { ssrc, seq, payload } => {
                    if ever_connected && lost_at.is_none() {
                        shared.mixer.lock().unwrap_or_else(|p| p.into_inner()).push(ssrc, seq, &payload);
                    }
                }
                LinkEvent::Lost => {
                    if lost_at.is_some() { continue; }
                    lost_at = Some(Instant::now());
                    // No implicit consent survives a transport loss, even if ICE
                    // later recovers. Release input + queued speech at this edge.
                    let was_granted = {
                        let mut gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
                        let granted = gate.consent;
                        gate.connected = false; gate.revoke(); ptt::reset(); granted
                    };
                    let cleared = clear_capture(&mut capture, &mut sender, &mut transport_epoch, transport.as_mut());
                    shared.mixer.lock().unwrap_or_else(|p| p.into_inner()).clear_received_audio();
                    on_event(EngineEvent::MediaLost);
                    if let Err(e) = cleared { failure = Some(e); break 'worker; }
                    if was_granted { on_event(EngineEvent::NoMic("Voice connection lost; microphone permission cleared".into())); }
                }
                LinkEvent::Back => {
                    if ever_connected && lost_at.take().is_some() {
                        // Preserve the revoked consent/join/mute flags.
                        shared.gate.lock().unwrap_or_else(|p| p.into_inner()).connected = true;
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
            let mut now = shared.mixer.lock().unwrap_or_else(|p| p.into_inner()).talking();
            if sender.talking > 0 && shared.gate.lock().unwrap_or_else(|p| p.into_inner()).current().is_some() {
                now.insert(0, ME);
            }
            if now != talking { talking = now.clone(); on_event(EngineEvent::Talking(now)); }
        }
    }

    // Complete physical/transport teardown before releasing queued barriers,
    // or notifying failure. Disconnect may happen concurrently with withdrawal.
    {
        let mut gate = shared.gate.lock().unwrap_or_else(|p| p.into_inner());
        gate.revoke(); gate.connected = false; gate.stop = true; ptt::reset();
    }
    drop(capture.take()); sender.clear(); transport.close(); drop(speakers.take());
    for ack in barriers { let _ = ack.send(()); }
    // Drop the receiver before invoking external code so any waiting control
    // whose barrier was queued at shutdown cannot deadlock.
    drop(controls);
    if let Some(e) = failure { on_event(EngineEvent::Failed(e)); }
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
    // Test seams model a queue that deliberately holds unsent encoded media.
    #[derive(Default)]
    struct FakeState {
        opens: AtomicUsize,
        closes: AtomicUsize,
        writes: AtomicUsize,
        wire: AtomicUsize,
        queue: AtomicUsize,
        purges: AtomicUsize,
        closed: AtomicBool,
        hold: AtomicBool,
        refuse_purge: AtomicBool,
        input_failure: AtomicBool,
        input_serial: AtomicU64,
        old_output_entered: AtomicBool,
        release_old_output: AtomicBool,
        events: Mutex<Vec<LinkEvent>>,
        callbacks: Mutex<Vec<OnFrame>>,
        pulls: Mutex<Vec<Pull>>,
        injection: Mutex<Option<(usize, ControlSender<()>)>>,
    }
    struct FakeAudio(Arc<FakeState>);
    struct FakeStream { state: Arc<FakeState>, input: bool, route: Option<DeviceRoute> }
    impl Stream for FakeStream {
        fn route(&self) -> Option<DeviceRoute> { self.route.clone() }
    }
    impl Drop for FakeStream {
        fn drop(&mut self) { if self.input { self.state.closes.fetch_add(1, Ordering::SeqCst); } }
    }
    impl Backend for FakeAudio {
        fn resolve_input(&self, id: Option<&str>) -> Result<Option<DeviceRoute>, String> {
            let serial = self.0.input_serial.load(Ordering::SeqCst);
            Ok((serial != 0).then(|| DeviceRoute { id: id.unwrap_or("fake-default").to_owned(), serial, instance: 7 }))
        }
        fn open_input_pinned(&self, id: Option<&str>, pin: Option<&DeviceRoute>, cb: OnFrame) -> Result<Box<dyn Stream>, String> {
            if self.resolve_input(id)?.as_ref() != pin { return Err("fake route was replaced".into()); }
            self.open_input(id, cb)
        }
        fn open_input(&self,_:Option<&str>,cb:OnFrame) -> Result<Box<dyn Stream>,String> {
            self.0.opens.fetch_add(1,Ordering::SeqCst);
            if self.0.input_failure.load(Ordering::SeqCst) { return Err("fake input failure".into()); }
            // Keep the callback so tests can deliberately deliver stale old-epoch PCM.
            self.0.callbacks.lock().unwrap().push(cb);
            Ok(Box::new(FakeStream { state:self.0.clone(),input:true,route:None }))
        }
        fn open_output(&self,id:Option<&str>,pull:Pull) -> Result<Box<dyn Stream>,String> {
            if id == Some("old-output") {
                self.0.old_output_entered.store(true,Ordering::SeqCst);
                wait_for(|| self.0.release_old_output.load(Ordering::SeqCst));
            }
            self.0.pulls.lock().unwrap().push(pull);
            let route=id.map(|id|DeviceRoute{id:id.to_owned(),serial:82,instance:7});
            Ok(Box::new(FakeStream { state:self.0.clone(),input:false,route }))
        }
    }
    struct FakeTransport(Arc<FakeState>);
    impl Transport for FakeTransport {
        fn ssrc(&self)->u32 { 1234 }
        fn send_audio(&mut self,_:u64,_:u32,payload:&[u8]) {
            assert!(!payload.is_empty());
            self.0.writes.fetch_add(1,Ordering::SeqCst);
            self.0.queue.fetch_add(1,Ordering::SeqCst);
        }
        fn expect_speakers(&mut self,_:&[u32]) {}
        fn step(&mut self,_:Duration,events:&mut Vec<LinkEvent>)->Result<(),String>{
            let mut e=self.0.events.lock().unwrap();
            events.append(&mut e);
            if !self.0.hold.load(Ordering::SeqCst) {
                let count=self.0.queue.swap(0,Ordering::SeqCst);
                self.0.wire.fetch_add(count,Ordering::SeqCst);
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
            // Never sleep while holding the engine's capture gate. Otherwise a
            // Windows scheduling quantum can starve its nonblocking callback.
            std::thread::sleep(Duration::from_millis(1));
        }
        fn discard_pending(&mut self)->Result<(),String>{
            self.0.purges.fetch_add(1,Ordering::SeqCst);
            if self.0.refuse_purge.load(Ordering::SeqCst) { return Err("fake purge failure".into()); }
            self.0.queue.store(0,Ordering::SeqCst); Ok(())
        }
        fn close(&mut self) {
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
        let fixture=Arc::new(FakeState::default());
        fixture.events.lock().unwrap().push(LinkEvent::Connected);
        let (tx,rx)=mpsc::channel();
        let e=Engine::start_transport(Box::new(FakeTransport(fixture.clone())),config,
            Box::new(FakeAudio(fixture.clone())),Box::new(move |event| {let _=tx.send(event);}));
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
        let (ack, delivered) = mpsc::channel();
        assert!(f.injection.lock().unwrap().replace((index, ack)).is_none());
        delivered.recv_timeout(Duration::from_secs(5)).expect("fake capture callback delivered");
    }
    fn pending_frame(f:&FakeState,index:usize) {
        f.hold.store(true,Ordering::SeqCst);
        inject(f, index);
        wait_for(|| f.queue.load(Ordering::SeqCst)>0);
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

    #[test]
    fn w15_late_output_cannot_claim_the_new_route() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,events)=engine(EngineConfig::default());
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
        assert_eq!(f.opens.load(Ordering::SeqCst),0);
    }

    #[test]
    fn voice_v7_receiver_plays_encoded_synthetic_frames_without_microphone() {
        let _serial=SERIAL.lock().unwrap_or_else(|p|p.into_inner());
        let (e,f,_)=engine(EngineConfig::default());
        e.set_speakers(vec![99]);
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
    fn voice_v7_roster_both_ways() {
        let mut r=Roster::default();r.set([(10,111),(20,222)]);
        assert_eq!(r.ssrcs(),vec![10,20]);assert_eq!(r.account(20),Some(222));assert_eq!(r.ssrc_of(111),Some(10));
        r.set([(30,333)]);assert_eq!(r.account(10),None);
    }
}
