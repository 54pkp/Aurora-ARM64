// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SteamInRust contributors
// From SteamInRust 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8,
// crates/voice/src/audio/none.rs. See the accompanying MIT LICENSE.

//! Non-Linux build compatibility only. This backend never opens a device.

use super::{Devices, OnFrame, Pull, Stream};

pub fn devices() -> Result<Devices, String> {
    Ok(Devices::default())
}

pub fn open_input(_device: Option<&str>, _on_frame: OnFrame) -> Result<Box<dyn Stream>, String> {
    Err("Voice chat audio isn't available on this system".into())
}

pub fn open_output(_device: Option<&str>, _pull: Pull) -> Result<Box<dyn Stream>, String> {
    Err("Voice chat audio isn't available on this system".into())
}
