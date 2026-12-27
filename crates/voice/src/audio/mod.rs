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

/// Gets each 20 ms from the microphone. Must return promptly.
pub type OnFrame = Box<dyn FnMut(&[f32]) + Send>;
/// Fills the next 20 ms for the speakers. Must return promptly.
pub type Pull = Box<dyn FnMut(&mut [f32]) + Send>;

/// A running playback/capture stream; dropping it stops it.
pub trait Stream: Send {
    /// Report a terminal backend failure. No capture is automatically reopened.
    /// Consumers should drop the stream and reacquire current consent before
    /// opening a fresh microphone after a routing change or session revocation.
    fn failure(&self) -> Option<String> {
        None
    }
}

/// Where audio comes from and goes to (tests use a stand-in).
pub trait Backend: Send {
    /// Only call from an engine with current explicit capture permission.
    fn open_input(&self, device: Option<&str>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String>;
    fn open_output(&self, device: Option<&str>, pull: Pull) -> Result<Box<dyn Stream>, String>;
}

/// The real devices. Holds neither preferences nor microphone consent.
pub struct System;

impl Backend for System {
    fn open_input(&self, device: Option<&str>, on_frame: OnFrame) -> Result<Box<dyn Stream>, String> {
        platform::open_input(device, on_frame)
    }

    fn open_output(&self, device: Option<&str>, pull: Pull) -> Result<Box<dyn Stream>, String> {
        platform::open_output(device, pull)
    }
}
