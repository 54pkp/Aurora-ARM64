// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SteamInRust contributors
// Adapted from SteamInRust 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8,
// crates/voice/src/audio/mod.rs. See the accompanying MIT LICENSE.

//! Microphones and speakers. Frames are 48 kHz mono, 20 ms each.

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(not(target_os = "linux"))]
#[path = "none.rs"]
mod platform;

// The clocked source contract is also exercised with synthetic timestamps on
// Windows; no platform/audio tool is selected by these tests.
#[cfg(any(target_os = "linux", test))]
#[path = "linux/presented.rs"]
pub(crate) mod presented;

// This file uses only portable Rust APIs. On non-Linux hosts compile its offline
// fixture tests too; never select that backend or spawn audio tools there.
#[cfg(all(test, not(target_os = "linux")))]
#[path = "linux.rs"]
#[allow(dead_code)]
mod linux_contract_tests;

/// A microphone or speaker the system knows about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// A stable device name that can be saved independently of a stream.
    pub id: String,
    pub name: String,
}

/// A service-observed route: node name, non-recycled object serial and
/// PipeWire core instance cookie. A preference string alone isn't a route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRoute {
    pub id: String,
    pub serial: u64,
    pub instance: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Devices {
    pub inputs: Vec<Device>,
    pub outputs: Vec<Device>,
}

/// Refresh the list from the system. Call from a worker, not the UI thread.
pub fn try_devices() -> Result<Devices, String> {
    platform::devices()
}

/// List what's plugged in, retaining the upstream convenience API.
pub fn devices() -> Devices {
    try_devices().unwrap_or_else(|error| {
        tracing::warn!("voice: can't list audio devices: {error}");
        Devices::default()
    })
}

/// Gets one complete 48 kHz mono frame (960 samples / 20 ms) from the
/// microphone. The borrowed samples do not outlive this call. Return promptly:
/// no waits on an actor, network, UI or a shared audio queue. Stream opens and
/// subsequent capture authorization remain the owning Engine's responsibility.
pub type OnFrame = Box<dyn FnMut(&[f32]) + Send>;
/// Fills the next 20 ms for the speakers. System clears the scratch frame to
/// silence before the callback; a partial/empty fill never replays its tail.
/// Return promptly. Startup silence and a complete pipe transfer alone are
/// not a service-route proof or a physical audio-loopback measurement.
/// An already-admitted callback/write can finish during irreversible stream
/// retirement; the caller still owns the exact current call/generation.
pub type Pull = Box<dyn FnMut(&mut [f32]) + Send>;

use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant, SystemTime};

/// A local discontinuity witness, not a device timestamp. Monotonic time
/// bounds normal operation; a second clock catches suspend platforms where
/// Instant pauses. A large clock correction also retires queued media rather
/// than pretending the pre/post-change age is known.
#[derive(Clone, Copy)]
pub(crate) struct PcmTime {
    pub(crate) monotonic: Instant,
    pub(crate) wall: SystemTime,
}

impl PcmTime {
    pub(crate) fn now() -> Self {
        Self { monotonic: Instant::now(), wall: SystemTime::now() }
    }

    pub(crate) fn exceeds(self, last: Self, limit: Duration) -> bool {
        // A supervisor may sample its clock before a newer transfer wins
        // the shared lock; that is not a backwards wall-clock correction.
        self.monotonic >= last.monotonic
            && (self.monotonic.saturating_duration_since(last.monotonic) >= limit
                || self.wall.duration_since(last.wall).unwrap_or_else(|backward| backward.duration()) >= limit)
    }
}

pub(crate) fn input_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("microphone selection or permission superseded".into())
    } else { Ok(()) }
}

pub(crate) fn output_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("speaker selection superseded".into())
    } else {
        Ok(())
    }
}

struct OutputControl {
    retired: AtomicBool,
    retire: Box<dyn Fn() + Send + Sync>,
    live: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    discard_pcm: Option<Box<dyn Fn() + Send + Sync>>,
    presented: Option<Arc<dyn crate::engine::PresentedReference>>,
}

/// Cloneable, exact-stream output retirement. The callback must be
/// nonblocking, idempotent, and close that stream's future write admission
/// synchronously. It must not join, reopen, flush, or inspect devices. Already
/// admitted I/O/hardware-buffered bytes are not promised erased.
#[derive(Clone)]
pub struct OutputRetirement(Arc<OutputControl>);
impl OutputRetirement {
    pub fn new(retire: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(OutputControl {
            retired: AtomicBool::new(false), retire: Box::new(retire),
            live: None, discard_pcm: None, presented: None,
        }))
    }

    /// Exact backend liveness and an atomic boundary over PCM already pulled
    /// but not yet written. Neither callback performs device I/O or waits.
    pub(crate) fn with_frame_control(
        retire: impl Fn() + Send + Sync + 'static,
        live: impl Fn() -> bool + Send + Sync + 'static,
        discard_pcm: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(OutputControl {
            retired: AtomicBool::new(false), retire: Box::new(retire),
            live: Some(Box::new(live)), discard_pcm: Some(Box::new(discard_pcm)), presented: None,
        }))
    }

    /// The optional source must be created by this exact clock-capable
    /// playback activation. Ordinary pw-cat and capture/local-monitor handles
    /// deliberately use with_frame_control/new and never attach a source.
    #[cfg(any(target_os = "linux", test))]
    #[allow(dead_code)] // Native SDK is optional; ordinary/Linux-no-SDK code has no provider.
    pub(crate) fn with_clocked_frame_control(
        retire: impl Fn() + Send + Sync + 'static,
        live: impl Fn() -> bool + Send + Sync + 'static,
        discard_pcm: impl Fn() + Send + Sync + 'static,
        source: Arc<presented::PresentedQueue>,
    ) -> Self {
        Self(Arc::new(OutputControl {
            retired: AtomicBool::new(false), retire: Box::new(retire),
            live: Some(Box::new(live)), discard_pcm: Some(Box::new(discard_pcm)),
            presented: if source.attach_once() { Some(source) } else { None },
        }))
    }

    pub(crate) fn presented_source(&self) -> Option<Arc<dyn crate::engine::PresentedReference>> {
        if !self.is_live() { return None; }
        self.0.presented.clone()
    }

    pub fn retire(&self) {
        if !self.0.retired.swap(true, Ordering::AcqRel) {
            if let Some(source)=&self.0.presented { source.retire_source(); }
            (self.0.retire)();
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        !self.0.retired.load(Ordering::Acquire)
            && self.0.live.as_ref().is_none_or(|live| live())
            && !self.0.retired.load(Ordering::Acquire)
    }

    pub(crate) fn discard_pcm(&self) {
        if self.is_live() {
            if let Some(source)=&self.0.presented { source.discard(); }
            if let Some(discard)=&self.0.discard_pcm { discard(); }
        }
    }
}

/// A running playback/capture stream; dropping it stops it.
pub trait Stream: Send {
    /// A confirmed live service route, if the backend can prove one.
    fn route(&self) -> Option<DeviceRoute> { None }
    /// Recheck the live output identity after the silent candidate is ready.
    /// System uses a fresh PipeWire graph, not a writable pipe or cached name.
    fn confirm_output_route(&self, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
        output_cancelled(cancelled)?;
        if let Some(error) = self.failure() {
            return Err(error);
        }
        self.route().ok_or_else(|| "speaker route was not confirmed by the audio service".into())
    }
    /// Nonblocking invalidation of an old playback callback before publication
    /// of its replacement. Drop still owns the actual teardown/reap.
    fn retire_output(&self) {}
    /// Playback must supply a handle for the same running stream before it
    /// can become the Engine's active output. Capture and legacy stand-ins
    /// need not implement it. Drop continues to own teardown and reap.
    fn output_retirement(&self)->Option<OutputRetirement>{None}
    /// Local self-test may seal an exact capture stream using the same
    /// nonblocking retirement handle; this is never a transport grant.
    #[doc(hidden)]
    fn local_input_retirement(&self) -> Option<OutputRetirement> { None }
    /// Report a terminal backend failure. No capture is automatically reopened.
    /// Consumers should drop the stream and reacquire current consent before
    /// opening a fresh microphone after a routing change or session revocation.
    fn failure(&self) -> Option<String> {
        None
    }
}

/// Where audio comes from and goes to (tests use a stand-in).
pub trait Backend: Send + Sync {
    /// A device selection receipt opens no capture stream.
    fn resolve_input(&self, _device: Option<&str>) -> Result<Option<DeviceRoute>, String> { Ok(None) }
    /// Reopen only the service route previously validated for this consent.
    fn open_input_pinned(&self, device: Option<&str>, expected: Option<&DeviceRoute>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String> {
        if expected.is_some() { return Err("audio backend cannot confirm the selected microphone".into()); }
        self.open_input(device, on_frame)
    }
    /// A cancellable graph read; it still opens no capture stream.
    fn resolve_input_candidate(&self, device: Option<&str>, cancelled: &AtomicBool) -> Result<Option<DeviceRoute>, String> {
        input_cancelled(cancelled)?;
        let route = self.resolve_input(device)?;
        input_cancelled(cancelled)?;
        Ok(route)
    }
    /// Backends that cannot interrupt their startup still have to discard a
    /// late stream. The engine supplies a separate, initially sealed callback.
    fn open_input_candidate(&self, device: Option<&str>, expected: Option<&DeviceRoute>,
        on_frame: OnFrame, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
        input_cancelled(cancelled)?;
        let stream = self.open_input_pinned(device, expected, on_frame)?;
        input_cancelled(cancelled)?;
        Ok(stream)
    }
    /// Local monitoring optionally pins an output route before opening it,
    /// rather than interpreting a selection string as a current device proof.
    fn resolve_local_output(&self, _device: &str, _cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
        Err("local playback route unavailable".into())
    }
    fn open_local_output(&self, _device: &str, _expected: &DeviceRoute, _pull: Pull,
        _cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
        Err("local playback route unavailable".into())
    }
    /// Only call from an engine with current explicit capture permission.
    fn open_input(&self, device: Option<&str>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String>;
    fn open_output(&self, device: Option<&str>, pull: Pull) -> Result<Box<dyn Stream>, String>;
    /// The backend can prove a fresh playback route and cancel a pending
    /// receive-only open. Never enables recovery for capture or legacy stubs.
    fn can_recover_output(&self) -> bool { false }
    /// Only backends with a cancellable, read-only exact route observation
    /// can rearm an exhausted retry budget on a genuinely new endpoint.
    fn can_observe_output_route(&self)->bool { false }
    fn observe_output_route(&self,_device:Option<&str>,_cancelled:&AtomicBool)->Result<DeviceRoute,String>{
        Err("voice output observation unavailable".into())
    }
    /// Open receive-only audio away from the transport/capture worker.
    fn open_output_candidate(&self, device: Option<&str>, pull: Pull, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
        output_cancelled(cancelled)?;
        self.open_output(device, pull)
    }

    /// Clock-capable playback is a call-engine purpose, not a generic
    /// ringer/local output. Existing fake/custom backends retain their
    /// exact candidate behavior unless they explicitly implement it.
    fn open_call_output_candidate(&self, device: Option<&str>, pull: Pull, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
        self.open_output_candidate(device, pull, cancelled)
    }
    /// For late hotplug recovery the observed identity is a restriction,
    /// never a preference that allows changing to some other output.
    fn open_call_output_pinned_candidate(&self,device:Option<&str>,expected:Option<&DeviceRoute>,
        pull:Pull,cancelled:&AtomicBool)->Result<Box<dyn Stream>,String>{
        if expected.is_some(){return Err("pinned call playback route unavailable".into());}
        self.open_call_output_candidate(device,pull,cancelled)
    }
}

/// The real devices. Holds neither preferences nor microphone consent.
pub struct System;

impl Backend for System {
    fn resolve_input(&self, device: Option<&str>) -> Result<Option<DeviceRoute>, String> {
        #[cfg(target_os = "linux")]
        { platform::resolve_input(device).map(Some) }
        #[cfg(not(target_os = "linux"))]
        { let _ = device; Err("Voice chat audio isn't available on this system".into()) }
    }

    fn open_input_pinned(&self, device: Option<&str>, expected: Option<&DeviceRoute>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String> {
        #[cfg(target_os = "linux")]
        { platform::open_input_pinned(device, expected, on_frame) }
        #[cfg(not(target_os = "linux"))]
        { let _ = expected; platform::open_input(device, on_frame) }
    }

    fn resolve_input_candidate(&self, device: Option<&str>, cancelled: &AtomicBool) -> Result<Option<DeviceRoute>, String> {
        #[cfg(target_os = "linux")]
        { platform::resolve_input_candidate(device, cancelled).map(Some) }
        #[cfg(not(target_os = "linux"))]
        { input_cancelled(cancelled)?; self.resolve_input(device) }
    }

    fn open_input_candidate(&self, device: Option<&str>, expected: Option<&DeviceRoute>,
        on_frame: OnFrame, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
        #[cfg(target_os = "linux")]
        { platform::open_input_candidate(device, expected, on_frame, cancelled) }
        #[cfg(not(target_os = "linux"))]
        { input_cancelled(cancelled)?; let stream = self.open_input_pinned(device, expected, on_frame)?;
          input_cancelled(cancelled)?; Ok(stream) }
    }

    fn resolve_local_output(&self, device: &str, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
        #[cfg(target_os = "linux")]
        { platform::resolve_local_output(device, cancelled) }
        #[cfg(not(target_os = "linux"))]
        { let _ = (device, cancelled); Err("local playback route unavailable".into()) }
    }

    fn open_local_output(&self, device: &str, expected: &DeviceRoute, pull: Pull,
        cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
        #[cfg(target_os = "linux")]
        { platform::open_local_output(device, expected, pull, cancelled) }
        #[cfg(not(target_os = "linux"))]
        { let _ = (device, expected, pull, cancelled); Err("local playback route unavailable".into()) }
    }

    fn open_input(&self, device: Option<&str>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String> {
        platform::open_input(device, on_frame)
    }

    fn open_output(&self, device: Option<&str>, pull: Pull) -> Result<Box<dyn Stream>, String> {
        platform::open_output(device, pull)
    }

    fn can_recover_output(&self) -> bool { cfg!(target_os = "linux") }
    fn can_observe_output_route(&self)->bool {cfg!(target_os="linux")}
    fn observe_output_route(&self,device:Option<&str>,cancelled:&AtomicBool)->Result<DeviceRoute,String>{
        #[cfg(target_os="linux")]
        {platform::observe_call_output_route(device,cancelled)}
        #[cfg(not(target_os="linux"))]
        {let _=(device,cancelled);Err("voice output observation unavailable".into())}
    }
    fn open_call_output_pinned_candidate(&self,device:Option<&str>,expected:Option<&DeviceRoute>,
        pull:Pull,cancelled:&AtomicBool)->Result<Box<dyn Stream>,String>{
        #[cfg(target_os="linux")]
        {platform::open_call_output_pinned_candidate(device,expected,pull,cancelled)}
        #[cfg(not(target_os="linux"))]
        {if expected.is_some(){return Err("pinned call playback route unavailable".into());}
          self.open_call_output_candidate(device,pull,cancelled)}
    }

    fn open_output_candidate(&self, device: Option<&str>, pull: Pull, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
        #[cfg(target_os = "linux")]
        { platform::open_output_candidate(device, pull, cancelled) }
        #[cfg(not(target_os = "linux"))]
        { output_cancelled(cancelled)?; platform::open_output(device, pull) }
    }
    fn open_call_output_candidate(&self, device: Option<&str>, pull: Pull, cancelled: &AtomicBool) -> Result<Box<dyn Stream>, String> {
        #[cfg(target_os = "linux")]
        { platform::open_call_output_candidate(device, pull, cancelled) }
        #[cfg(not(target_os = "linux"))]
        { self.open_output_candidate(device, pull, cancelled) }
    }
}
