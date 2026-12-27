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

//! Push-to-talk is supplied only by the application's authorized focused input
//! route. No platform-global key state, polling, hooks, or device enumeration.

/// Canonical key names compatible with saved settings. Lower-case and unknown
/// names are deliberately rejected. J5 must map only real press/release pairs.
pub const KEYS: &[&str] = &[
    "A","B","C","D","E","F","G","H","I","J","K","L","M","N","O","P","Q","R","S","T","U","V","W","X","Y","Z",
    "0","1","2","3","4","5","6","7","8","9","F1","F2","F3","F4","F5","F6","F7","F8","F9","F10",
    "F11","F12","F13","F14","F15","F16","F17","F18","F19","F20",
    "Space","Tab","Backquote","MouseMiddle","Mouse4","Mouse5","PadL3","PadR3",
];

pub const PAD_KEYS: &[&str] = &["PadL3", "PadR3"];
pub fn root_keys() -> impl Iterator<Item = &'static str> {
    KEYS.iter().copied().filter(|key| !PAD_KEYS.contains(key))
}

/// Plain identity only; never a grant or a transport handle.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum PadTarget {Friend(u64), Room{group:u64,room:u64}}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct PadCall { pub owner:u64,pub epoch:u64,pub generation:u64,pub target:PadTarget }
impl PadCall {
    pub(crate) fn valid(self)->bool { self.owner!=0 && self.epoch!=0 && self.generation!=0
        && match self.target {PadTarget::Friend(id)=>id!=0,PadTarget::Room{group,room}=>group!=0 && room!=0} }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyState {
    pub(crate) down: bool,
    pub(crate) epoch: u64,
    pub(crate) pad_call: Option<PadCall>,
}
const UP: KeyState = KeyState { down: false, epoch: 0, pad_call:None };

struct Held {
    keys: [KeyState; KEYS.len()],
    pad_generation: u64,
}
impl Held {
    const fn new() -> Self { Self { keys: [UP; KEYS.len()], pad_generation: 1 } }
    fn set(&mut self, key: &str, down: bool) {
        if let Some(i) = KEYS.iter().position(|name| *name == key) {
            let v = &mut self.keys[i];
            if v.down != down {
                v.epoch = v.epoch.wrapping_add(1);
                v.down = down;
            }
        }
    }
    fn reset(&mut self) {
        self.pad_generation = self.pad_generation.wrapping_add(1);
        for v in &mut self.keys {
            v.epoch = v.epoch.wrapping_add(1);
            v.down = false; v.pad_call=None;
        }
    }
    fn state(&self, key: &str) -> KeyState {
        KEYS.iter().position(|name| *name == key).map_or(UP, |i| self.keys[i])
    }
}
static HELD: std::sync::Mutex<Held> = std::sync::Mutex::new(Held::new());

pub fn known(key: &str) -> bool { KEYS.contains(&key) }

/// Only the already authorized focused root input consumer may call this.
/// Repeat press events must be filtered upstream; never synthesize a press on focus gain.
pub fn set_key(key: &str, down: bool) {
    if !PAD_KEYS.contains(&key) { HELD.lock().unwrap_or_else(|p| p.into_inner()).set(key, down); }
}

/// WindowFocused(false), focus loss, account/connection change and call/key
/// replacement all invoke this. A new physical edge is needed after reset.
pub fn reset() { HELD.lock().unwrap_or_else(|p| p.into_inner()).reset(); }

/// An actor consent/revoke/reset (including regrant in the same call) cuts the
/// physical adapter's sample epoch. A raw pad event cannot grant consent.
pub fn pad_generation() -> u64 { HELD.lock().unwrap_or_else(|p| p.into_inner()).pad_generation }
pub fn retire_pad() {
    let mut h=HELD.lock().unwrap_or_else(|p| p.into_inner());
    h.pad_generation=h.pad_generation.wrapping_add(1);
    for key in PAD_KEYS { h.set(key,false); }
}
pub fn publish_pad(generation:u64, call:PadCall, key:&str, down:bool) -> bool {
    let mut h=HELD.lock().unwrap_or_else(|p| p.into_inner());
    if h.pad_generation!=generation || !call.valid() || !PAD_KEYS.contains(&key) { return false; }
    let Some(i)=KEYS.iter().position(|k|*k==key) else{return false};
    let v = &mut h.keys[i]; let bound=down.then_some(call);
    if v.down!=down || v.pad_call!=bound {v.epoch=v.epoch.wrapping_add(1);v.down=down;v.pad_call=bound;}
    true
}

pub fn is_down(key: &str) -> bool {
    HELD.lock().unwrap_or_else(|p| p.into_inner()).state(key).down
}

/// Serialize the final send/step with a real key-up/reset edge. Do not hold this
/// lock during device discovery, open/close, or callbacks. The caller's
/// transport step must be bounded. No input resumes from a prior epoch.
pub(crate) fn with_key<R>(key: Option<&str>, f: impl FnOnce(KeyState) -> R) -> R {
    let held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    f(key.map_or(KeyState { down: true, epoch: 0, pad_call:None }, |k| held.state(k)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn voice_ptt_held_is_edge_and_epoch_scoped() {
        let mut h = Held::new();
        assert_eq!(h.state("F20"), UP);
        h.set("F20", true);
        let a = h.state("F20");
        assert!(a.down);
        h.set("F20", true); // repeated keydown is not a new authorization
        assert_eq!(h.state("F20"), a);
        h.set("F19", true);
        assert_eq!(h.state("F20"), a);
        h.set("F20", false);
        assert!(!h.state("F20").down);
        h.set("F20", true);
        assert_ne!(h.state("F20").epoch, a.epoch);
        h.reset();
        assert!(!h.state("F20").down && !h.state("F19").down);
        h.set("unknown", true);
        assert_eq!(h.state("unknown"), UP);
        assert!(!known("CapsLock")); assert!(!known("LeftCtrl")); // toggle semantics cannot guarantee key release
        assert!(!known("f20"));
        assert!(known("Mouse4"));
    }
}
