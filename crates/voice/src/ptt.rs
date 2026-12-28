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
/// Legacy enumeration of saved root key names. Use `root_assignable` for
/// active bindings and new settings; old names remain known for migration.
pub fn root_keys() -> impl Iterator<Item = &'static str> {
    KEYS.iter().copied().filter(|key| !PAD_KEYS.contains(key))
}

/// Root navigation/editing wins over PTT for these canonical key names.
pub fn root_reserved_key(key: &str) -> bool {
    matches!(
        key,
        "Tab" | "Space" | "F1" | "F2" | "Escape" | "Home"
            | "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight"
            | "Enter" | "PageUp" | "PageDown" | "Q" | "E" | "X" | "Y" | "M"
            | "OpenBracket" | "CloseBracket" | "W" | "A" | "S" | "D"
    )
}

/// The one policy for assigning keyboard/mouse PTT. PadL3/R3 never enter it.
pub fn root_assignable(key: &str) -> bool {
    known(key) && !PAD_KEYS.contains(&key) && !root_reserved_key(key)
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
    root_generation: u64,
    root_binding: Option<&'static str>,
}
impl Held {
    const fn new() -> Self {
        Self { keys: [UP; KEYS.len()], pad_generation: 1, root_generation: 1, root_binding: None }
    }
    fn set(&mut self, key: &str, down: bool) {
        if let Some(i) = KEYS.iter().position(|name| *name == key) {
            let v = &mut self.keys[i];
            if v.down != down {
                v.epoch = v.epoch.wrapping_add(1);
                v.down = down;
            }
        }
    }
    // A UI-root scope change never invalidates the independent pad lease.
    fn retire_root(&mut self) {
        self.root_generation = self.root_generation.wrapping_add(1);
        self.root_binding = None;
        for (name, state) in KEYS.iter().zip(self.keys.iter_mut()) {
            if !PAD_KEYS.contains(name) {
                state.epoch = state.epoch.wrapping_add(1);
                state.down = false;
                state.pad_call = None;
            }
        }
    }

    fn replace_root_binding(&mut self, generation: u64, key: Option<&str>) -> Option<u64> {
        if self.root_generation != generation {
            return None;
        }
        let binding = match key {
            Some(key) if root_assignable(key) => {
                Some(KEYS.iter().copied().find(|candidate| *candidate == key)?)
            }
            Some(_) => return None,
            None => None,
        };
        self.retire_root();
        self.root_binding = binding;
        Some(self.root_generation)
    }

    fn publish_root(&mut self, generation: u64, key: &str, down: bool) -> bool {
        if self.root_generation != generation || self.root_binding != Some(key) || !root_assignable(key) {
            return false;
        }
        self.set(key, down);
        true
    }

    fn retire_pad(&mut self) {
        self.pad_generation = self.pad_generation.wrapping_add(1);
        for (name, state) in KEYS.iter().zip(self.keys.iter_mut()) {
            if PAD_KEYS.contains(name) {
                // The retired lease owns neither an edge nor a call identity,
                // even if a release was already observed before revocation.
                state.epoch = state.epoch.wrapping_add(1);
                state.down = false;
                state.pad_call = None;
            }
        }
    }

    fn publish_pad(&mut self, generation:u64, call:PadCall, key:&str, down:bool) -> bool {
        if self.pad_generation!=generation || !call.valid() || !PAD_KEYS.contains(&key) { return false; }
        let Some(i)=KEYS.iter().position(|k|*k==key) else{return false};
        let v = &mut self.keys[i]; let bound=down.then_some(call);
        if v.down!=down || v.pad_call!=bound {v.epoch=v.epoch.wrapping_add(1);v.down=down;v.pad_call=bound;}
        true
    }

    fn reset(&mut self) {
        self.pad_generation = self.pad_generation.wrapping_add(1);
        self.root_generation = self.root_generation.wrapping_add(1);
        self.root_binding = None;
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

/// Only the native focused ROOT input adapter replaces this binding. It must
/// check its current call/focus/consent projection before presenting a key.
pub fn replace_root_binding(generation: u64, key: Option<&str>) -> Option<u64> {
    HELD.lock().unwrap_or_else(|p| p.into_inner()).replace_root_binding(generation, key)
}

pub fn root_generation() -> u64 {
    HELD.lock().unwrap_or_else(|p| p.into_inner()).root_generation
}

/// Root-only revocation; true call/consent changes still use `reset` for both.
pub fn retire_root() {
    HELD.lock().unwrap_or_else(|p| p.into_inner()).retire_root();
}

/// Generation and currently authorized binding are checked under the same
/// lock as the key edge and the engine's final send/step admission.
pub fn publish_root(generation: u64, key: &str, down: bool) -> bool {
    HELD.lock().unwrap_or_else(|p| p.into_inner()).publish_root(generation, key, down)
}

// The fake-engine regressions inject synthetic input without a UI. Production
// has no unscoped setter; it must pass through publish_root or publish_pad.
#[cfg(test)]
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
    HELD.lock().unwrap_or_else(|p| p.into_inner()).retire_pad();
}
pub fn publish_pad(generation:u64, call:PadCall, key:&str, down:bool) -> bool {
    HELD.lock().unwrap_or_else(|p| p.into_inner()).publish_pad(generation, call, key, down)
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
    fn w22_root_publication_requires_current_epoch_and_binding() {
        let mut h = Held::new();
        let before = h.root_generation;
        assert!(!h.publish_root(before, "Mouse4", true));
        let active = h.replace_root_binding(before, Some("Mouse4")).unwrap();
        assert!(!h.publish_root(before, "Mouse4", true));
        assert!(!h.publish_root(active, "V", true));
        assert!(!h.publish_root(active, "PadL3", true));
        assert!(h.publish_root(active, "Mouse4", true));
        h.reset();
        assert_eq!(h.root_binding, None);
        assert!(!h.state("Mouse4").down);
        assert!(!h.publish_root(active, "Mouse4", true));
        assert!(h.replace_root_binding(active, Some("Mouse4")).is_none());
        assert!(!h.publish_root(h.root_generation, "Mouse4", true));
    }

    #[test]
    fn w22_root_retire_does_not_cut_the_pad_epoch() {
        let mut h = Held::new();
        let root = h.replace_root_binding(h.root_generation, Some("Mouse4")).unwrap();
        assert!(h.publish_root(root, "Mouse4", true));
        let pad = h.pad_generation;
        let call = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        let idx = KEYS.iter().position(|name| *name == "PadR3").unwrap();
        h.keys[idx] = KeyState { down: true, epoch: 3, pad_call: Some(call) };
        let pad_state = h.state("PadR3");
        h.retire_root();
        assert!(!h.state("Mouse4").down);
        assert_eq!(h.pad_generation, pad);
        assert_eq!(h.state("PadR3"), pad_state);
        assert!(!h.publish_root(root, "Mouse4", true));
        let current = h.replace_root_binding(h.root_generation, Some("Mouse4")).unwrap();
        assert!(h.publish_root(current, "Mouse4", true));
        let root_state = h.state("Mouse4");
        h.retire_pad();
        assert_eq!(h.root_generation, current);
        assert_eq!(h.state("Mouse4"), root_state);
        assert!(!h.state("PadR3").down && h.state("PadR3").pad_call.is_none());
        h.reset();
        assert!(!h.state("PadR3").down && h.state("PadR3").pad_call.is_none());
    }

    #[test]
    fn w22_root_assignability_preserves_legacy_key_recognition() {
        for key in ["Tab", "Space", "F1", "W", "Q", "PadL3", "PadR3"] {
            assert!(known(key));
            assert!(!root_assignable(key));
        }
        assert!(root_reserved_key("Escape"));
        assert!(root_keys().any(|key| key == "Tab"));
        assert!(root_keys().all(|key| !PAD_KEYS.contains(&key)));
        for key in ["V", "F20", "Backquote", "Mouse4"] {
            assert!(root_assignable(key));
        }
        assert!(!root_assignable("mouse4"));
    }
    #[test]
    fn w36_pad_revoke_discards_held_identity_and_old_edges() {
        let mut h = Held::new();
        let call = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Room {group: 1, room: 2} };
        let root = h.replace_root_binding(h.root_generation, Some("Mouse4")).unwrap();
        assert!(h.publish_root(root, "Mouse4", true));
        let before = h.pad_generation;
        assert!(h.publish_pad(before, call, "PadR3", true));
        let old = h.state("PadR3");
        let idle = h.state("PadL3");
        h.retire_pad();
        assert_eq!(h.state("PadR3"), KeyState { epoch: old.epoch.wrapping_add(1), ..UP });
        assert_eq!(h.state("PadL3"), KeyState { epoch: idle.epoch.wrapping_add(1), ..UP });
        assert!(!h.publish_pad(before, call, "PadR3", true));
        assert!(!h.publish_pad(before, call, "PadR3", false));
        assert!(h.state("Mouse4").down);
        let now = h.pad_generation;
        let new_call = PadCall { generation: 10, ..call };
        assert!(h.publish_pad(now, new_call, "PadR3", false));
        assert!(h.publish_pad(now, new_call, "PadR3", true));
        let current = h.state("PadR3");
        assert_eq!(current.pad_call, Some(new_call));
        assert_ne!(current.epoch, old.epoch);
        assert!(!h.publish_pad(before, call, "PadR3", false));
        assert_eq!(h.state("PadR3"), current);
        h.reset();
        assert!(!h.state("Mouse4").down && !h.state("PadR3").down);
        assert!(h.state("PadR3").pad_call.is_none());
    }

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
