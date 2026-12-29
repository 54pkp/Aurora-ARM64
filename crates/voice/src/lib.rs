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

//! Steam voice chat.
//!
//! Nobody connects to anybody else directly: every person, on any client,
//! has one encrypted audio connection to a Valve voice server, and that
//! server passes the audio around.
//!
//! - [`sdp`]: the text the two sides swap to set the connection up (through
//!   the normal Steam connection).
//! - [`link`]: the connection itself.
//! - [`codec`]: Opus, the voice format Steam uses.
//! - [`mix`]: evens out each person's packets and mixes them together.
//! - [`audio`]: microphones and speakers.
//! - [`ptt`]: whether the push-to-talk key is held.
//! - [`engine`]: runs all of it during a call.

pub mod audio;
pub mod local_monitor;
pub mod codec;
pub mod engine;
mod input_processing;
pub mod link;
pub mod mix;
pub mod ptt;
pub mod ring;
pub mod sdp;

pub use audio::{Device, Devices};
pub use engine::{Engine, EngineConfig, EngineEvent};
pub use input_processing::{InputProcessingConfig, NoiseGateLevel};
pub use link::{Connected, Link, LinkEvent};
pub use sdp::Description;
