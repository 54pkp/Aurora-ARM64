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
const RETIRED_EPOCH: u64 = u64::MAX;

impl KeyState {
    fn publish(&mut self, down: bool, pad_call: Option<PadCall>) -> bool {
        if self.epoch == RETIRED_EPOCH {
            return !down;
        }
        let pad_call = if down { pad_call } else { None };
        if (self.down, self.pad_call) != (down, pad_call) {
            let epoch = self.epoch.saturating_add(1);
            // An exhausted key stays UP. Never recycle a capture epoch:
            // the worker compares it with a previously queued permit.
            *self = if epoch == RETIRED_EPOCH {
                Self { epoch, ..UP }
            } else {
                Self { down, epoch, pad_call }
            };
        }
        !down || self.down
    }

    fn retire(&mut self) {
        *self = Self { epoch: self.epoch.saturating_add(1), ..UP };
    }
}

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
    fn set(&mut self, key: &str, down: bool) -> bool {
        let Some(i) = KEYS.iter().position(|name| *name == key) else { return false; };
        self.keys[i].publish(down, None)
    }
    // A UI-root scope change never invalidates the independent pad lease.
    fn retire_root(&mut self) {
        self.root_generation = self.root_generation.saturating_add(1);
        self.root_binding = None;
        for (name, state) in KEYS.iter().zip(self.keys.iter_mut()) {
            if !PAD_KEYS.contains(name) {
                state.retire();
            }
        }
    }

    fn replace_root_binding(&mut self, generation: u64, key: Option<&str>) -> Option<u64> {
        if self.root_generation != generation || generation == RETIRED_EPOCH {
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
        if self.root_generation == RETIRED_EPOCH {
            return None;
        }
        self.root_binding = binding;
        Some(self.root_generation)
    }

    fn publish_root(&mut self, generation: u64, key: &str, down: bool) -> bool {
        if self.root_generation != generation || generation == RETIRED_EPOCH
            || self.root_binding != Some(key) || !root_assignable(key)
        {
            return false;
        }
        self.set(key, down)
    }

    fn retire_pad(&mut self) {
        self.pad_generation = self.pad_generation.saturating_add(1);
        for (name, state) in KEYS.iter().zip(self.keys.iter_mut()) {
            if PAD_KEYS.contains(name) {
                // The retired lease owns neither an edge nor a call identity,
                // even if a release was already observed before revocation.
                state.retire();
            }
        }
    }

    fn publish_pad(&mut self, generation:u64, call:PadCall, key:&str, down:bool) -> bool {
        if self.pad_generation != generation || generation == RETIRED_EPOCH
            || !call.valid() || !PAD_KEYS.contains(&key)
        {
            return false;
        }
        let Some(i) = KEYS.iter().position(|k| *k == key) else { return false; };
        let key = &mut self.keys[i];
        // A queued release belongs to the exact call that acquired this key,
        // not just to its pad reader generation. Do not erase a newer hold.
        if !down && key.down && key.pad_call != Some(call) {
            return false;
        }
        key.publish(down, Some(call))
    }

    fn reset(&mut self) {
        self.retire_root();
        self.retire_pad();
    }
    fn state(&self, key: &str) -> KeyState {
        KEYS.iter().position(|name| *name == key).map_or(UP, |i| self.keys[i])
    }

    fn activity_is_current(&self, key: &str, call: PadCall, epoch: u64) -> bool {
        if !call.valid() || epoch == 0 || epoch == RETIRED_EPOCH {
            return false;
        }
        let held = self.state(key);
        held.down && held.epoch == epoch && if PAD_KEYS.contains(&key) {
            held.pad_call == Some(call)
        } else {
            self.root_binding == Some(key) && held.pad_call.is_none()
        }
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

/// Read-only UI check for the same physical edge that produced actor speech.
/// A current held level alone cannot relight a sample from before release.
pub fn activity_is_current(key: &str, call: PadCall, epoch: u64) -> bool {
    HELD.lock().unwrap_or_else(|p| p.into_inner()).activity_is_current(key, call, epoch)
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
    fn m25f_activity_proof_dies_on_release_focus_cut_and_new_press() {
        let call = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        let replacement = PadCall { generation: 10, ..call };
        let mut h = Held::new();
        let root = h.replace_root_binding(h.root_generation, Some("V")).unwrap();
        assert!(h.publish_root(root, "V", true));
        let first = h.state("V").epoch;
        assert!(h.activity_is_current("V", call, first));
        assert!(!h.activity_is_current("Mouse4", call, first));
        assert!(h.publish_root(root, "V", false));
        assert!(!h.activity_is_current("V", call, first));
        assert!(h.publish_root(root, "V", true));
        assert!(!h.activity_is_current("V", call, first));
        let again = h.state("V").epoch;
        assert!(h.activity_is_current("V", call, again));
        h.retire_root(); // focus/panel loss also cuts a press with no release event
        assert!(!h.activity_is_current("V", call, again));
        assert!(!h.publish_root(root, "V", true));

        assert!(h.publish_pad(h.pad_generation, call, "PadR3", true));
        let pad = h.state("PadR3").epoch;
        assert!(h.activity_is_current("PadR3", call, pad));
        assert!(!h.activity_is_current("PadR3", replacement, pad));
        h.reset(); // mute/call change cuts both producers
        assert!(!h.activity_is_current("PadR3", call, pad));
    }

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
    fn m26o_late_pad_release_cannot_clear_another_channel_or_rejoined_call() {
        let friend = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        let room = PadCall { generation: 10, target: PadTarget::Room { group: 1, room: 2 }, ..friend };
        let rejoined = PadCall { generation: 11, ..room };
        let mut h = Held::new();
        let root = h.replace_root_binding(h.root_generation, Some("Mouse4")).unwrap();
        assert!(h.publish_root(root, "Mouse4", true));
        let mouse = h.state("Mouse4");
        let mut previous = friend;
        let pad = h.pad_generation;
        assert!(h.publish_pad(pad, friend, "PadR3", true));
        for current in [room, rejoined] {
            assert!(h.publish_pad(pad, previous, "PadR3", false));
            assert!(h.publish_pad(pad, current, "PadR3", true));
            let pressed = h.state("PadR3");
            assert!(!h.publish_pad(pad, previous, "PadR3", false));
            assert_eq!(h.state("PadR3"), pressed);
            assert!(h.activity_is_current("PadR3", current, pressed.epoch));
            assert!(!h.activity_is_current("PadR3", previous, pressed.epoch));
            assert_eq!(h.state("Mouse4"), mouse);
            previous = current;
        }
        assert!(h.publish_pad(pad, rejoined, "PadR3", false));
        assert!(!h.state("PadR3").down);
        h.reset(); // menu/focus/exit revokes both producer epochs
        assert!(!h.publish_pad(pad, rejoined, "PadR3", true));
        assert!(!h.publish_root(root, "Mouse4", true));
        assert!(!h.state("Mouse4").down && !h.state("PadR3").down);
    }

    #[test]
    fn m42v_cross_source_rejoin_rejects_old_edges_without_blocking_fresh_press() {
        let old_call = PadCall { owner: 7, epoch: 8, generation: 9,
            target: PadTarget::Room { group: 1, room: 2 } };
        let rejoined = PadCall { generation: 10, ..old_call };
        let mut held = Held::new();
        let old_pad = held.pad_generation;
        assert!(held.publish_pad(old_pad, old_call, "PadR3", true));
        let old_edge = held.state("PadR3");

        held.reset(); // leave while still held
        let root = held.replace_root_binding(held.root_generation, Some("Mouse4")).unwrap();
        assert!(held.publish_root(root, "Mouse4", true));
        let mouse_edge = held.state("Mouse4");
        assert!(held.publish_root(root, "Mouse4", true));
        assert_eq!(held.state("Mouse4"), mouse_edge, "duplicate down cannot mint an edge");
        assert!(!held.publish_pad(old_pad, old_call, "PadR3", true));
        assert!(!held.publish_pad(old_pad, old_call, "PadR3", false));
        assert!(!held.state("PadR3").down);
        assert!(held.activity_is_current("Mouse4", rejoined, mouse_edge.epoch));

        held.reset(); // switch from mouse to pad while the mouse is still held
        let new_pad = held.pad_generation;
        assert!(!held.publish_root(root, "Mouse4", true));
        assert!(!held.publish_root(root, "Mouse4", false));
        assert!(!held.state("Mouse4").down);
        assert!(held.publish_pad(new_pad, rejoined, "PadR3", false)); // new reader's neutral
        assert!(held.publish_pad(new_pad, rejoined, "PadR3", true));
        let fresh = held.state("PadR3");
        assert_ne!(fresh.epoch, old_edge.epoch);
        assert!(held.activity_is_current("PadR3", rejoined, fresh.epoch));
        assert!(!held.publish_pad(old_pad, old_call, "PadR3", false));
        assert!(!held.publish_pad(new_pad, old_call, "PadR3", false));
        assert_eq!(held.state("PadR3"), fresh);
        assert!(held.publish_pad(new_pad, rejoined, "PadR3", true));
        assert_eq!(held.state("PadR3"), fresh);
        assert!(held.publish_pad(new_pad, rejoined, "PadR3", false));
        assert!(!held.activity_is_current("PadR3", rejoined, fresh.epoch));
        assert!(held.publish_pad(new_pad, rejoined, "PadR3", true));
        assert_ne!(held.state("PadR3").epoch, fresh.epoch);
    }

    #[test]
    fn m43t_pad_owner_and_binding_cut_keeps_only_fresh_reenabled_edge() {
        let before = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        let after = PadCall { owner: 13, epoch: 14, generation: 15,
            target: PadTarget::Room { group: 1, room: 2 } };
        let (left, right) = ("PadL3", "PadR3");
        let mut held = Held::new();
        let root = held.replace_root_binding(held.root_generation, Some("Mouse4")).unwrap();
        assert!(held.publish_root(root, "Mouse4", true));
        let mouse = held.state("Mouse4");

        let old_lease = held.pad_generation;
        assert!(held.publish_pad(old_lease, before, left, true));
        let old = held.state(left);
        assert!(held.activity_is_current(left, before, old.epoch));
        held.retire_pad(); // leaving the input scope cuts the first owner's hold
        let disabled = held.pad_generation;
        assert!(!held.state(left).down);
        assert!(held.state(left).pad_call.is_none());
        assert!(!held.activity_is_current(left, before, old.epoch));
        assert!(!held.publish_pad(old_lease, before, left, true)); // queued repeat
        assert!(!held.publish_pad(old_lease, before, left, false)); // late release

        held.retire_pad(); // re-enter with the successor owner and binding
        let current_lease = held.pad_generation;
        assert!(!held.publish_pad(disabled, after, right, true));
        assert!(!held.state(left).down && !held.state(right).down);
        assert!(held.publish_pad(current_lease, after, right, false)); // the reader's fresh neutral
        assert!(held.publish_pad(current_lease, after, right, true));
        let fresh = held.state(right);
        assert!(held.activity_is_current(right, after, fresh.epoch));
        assert!(!held.activity_is_current(right, before, fresh.epoch));
        assert!(held.publish_pad(current_lease, after, right, true));
        assert!(!held.publish_pad(old_lease, before, left, false));
        assert!(!held.publish_pad(current_lease, before, right, false));
        assert_eq!(held.state(right), fresh);
        assert!(held.publish_pad(current_lease, after, right, false));
        assert!(!held.activity_is_current(right, after, fresh.epoch));
        assert!(held.state(right).pad_call.is_none());
        assert_eq!(held.state("Mouse4"), mouse); // pad-only cut never retargets ROOT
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

    // Queue markers stand in for frame identities, never real PCM. Model only
    // the key-side permit comparison at the engine's final send; the engine's
    // fake transport tests cover actual buffer disposal and wire admission.
    fn released_markers(held: &Held, key: &str, muted: bool, queued: &[(u64, u8)]) -> Vec<u8> {
        let live = held.state(key);
        queued.iter().filter_map(|&(epoch, marker)| {
            (live.down && !muted && live.epoch == epoch).then_some(marker)
        }).collect()
    }

    #[test]
    fn w52_talk_release_queued_markers_need_the_current_key_edge() {
        let mut held = Held::new();
        let key = "Mouse4";
        let generation = held.replace_root_binding(held.root_generation, Some(key)).unwrap();
        assert!(held.publish_root(generation, key, true));
        let first = held.state(key).epoch;
        let buffered = [(first, 1), (first, 2)];
        assert!(held.publish_root(generation, key, true));
        assert_eq!(released_markers(&held, key, false, &buffered), vec![1, 2]);
        assert!(released_markers(&held, key, true, &buffered).is_empty());

        assert!(held.publish_root(generation, key, false));
        assert!(released_markers(&held, key, false, &buffered).is_empty());
        assert!(held.publish_root(generation, key, true));
        let current = held.state(key).epoch;
        assert_ne!(first, current);
        let staged = [(first, 1), (current, 3), (first, 2)];
        assert_eq!(released_markers(&held, key, false, &staged), vec![3]);

        let focused_off = held.replace_root_binding(generation, None).unwrap();
        assert!(!held.publish_root(generation, key, true));
        assert!(released_markers(&held, key, false, &staged).is_empty());
        let refocused = held.replace_root_binding(focused_off, Some(key)).unwrap();
        assert!(held.publish_root(refocused, key, true));
        assert!(released_markers(&held, key, false, &staged).is_empty());
        let latest = [(held.state(key).epoch, 4)];
        assert_eq!(released_markers(&held, key, false, &latest), vec![4]);
        held.reset(); // cancellation retires both adapters
        assert!(!held.publish_root(refocused, key, true));
        assert!(released_markers(&held, key, false, &latest).is_empty());
    }

    #[test]
    fn m44r_drawer_back_and_focus_cut_keep_only_fresh_source_edges() {
        let mut held = Held::new();
        let call = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        let key = "V";
        let pad = "PadR3";


        // A narrow root focus cut and the all-input drawer cut are distinct.
        // Interleave the two authorized publishers at this state-machine
        // boundary; the application still chooses a single capture binding.
        let root_lease = held.replace_root_binding(held.root_generation, Some(key)).unwrap();
        let pad_lease = held.pad_generation;
        assert!(held.publish_root(root_lease, key, true));
        assert!(held.publish_pad(pad_lease, call, pad, true));
        let root_edge = held.state(key).epoch;
        let pad_edge = held.state(pad).epoch;
        let old_pad_frames = [(pad_edge, 2)];

        held.retire_root();
        assert!(!held.activity_is_current(key, call, root_edge));
        assert!(!held.publish_root(root_lease, key, true));
        assert!(held.activity_is_current(pad, call, pad_edge));
        assert_eq!(held.pad_generation, pad_lease);

        let before_drawer = held.replace_root_binding(held.root_generation, Some(key)).unwrap();
        assert!(held.publish_root(before_drawer, key, true));
        let before_drawer_edge = held.state(key).epoch;
        let old_root_frames = [(root_edge, 1), (before_drawer_edge, 3)];

        // Opening a drawer and backing out both retire rather than grant.
        // Neither old-generation downs nor releases are new physical edges.
        for retired_root in [before_drawer, before_drawer + 1] {
            let retired_pad = held.pad_generation;
            held.reset();
            assert!(!held.publish_root(retired_root, key, true));
            assert!(!held.publish_root(retired_root, key, false));
            assert!(!held.publish_pad(retired_pad, call, pad, true));
            assert!(!held.publish_pad(retired_pad, call, pad, false));
            assert!(released_markers(&held, key, false, &old_root_frames).is_empty());
            assert!(released_markers(&held, pad, false, &old_pad_frames).is_empty());
        }

        let root = held.replace_root_binding(held.root_generation, Some(key)).unwrap();
        let live_pad = held.pad_generation;
        assert!(held.publish_root(root, key, false)); // fresh observed release
        assert!(held.publish_pad(live_pad, call, pad, false)); // fresh observed neutral
        assert!(held.publish_pad(live_pad, call, pad, true));
        assert!(held.publish_root(root, key, true));
        let fresh_root = held.state(key);
        let fresh_pad = held.state(pad);
        assert!(held.activity_is_current(key, call, fresh_root.epoch));
        assert!(held.activity_is_current(pad, call, fresh_pad.epoch));
        assert!(released_markers(&held, key, false, &old_root_frames).is_empty());
        assert!(released_markers(&held, pad, false, &old_pad_frames).is_empty());

        assert!(held.publish_root(root, key, true));
        assert!(held.publish_pad(live_pad, call, pad, true));
        assert!(!held.publish_root(before_drawer, key, false));
        assert!(!held.publish_pad(pad_lease, call, pad, false));
        assert_eq!(held.state(key), fresh_root);
        assert_eq!(held.state(pad), fresh_pad);
        assert_eq!(released_markers(&held, key, false, &[(fresh_root.epoch, 4)]), vec![4]);
        assert_eq!(released_markers(&held, pad, false, &[(fresh_pad.epoch, 5)]), vec![5]);
        assert!(held.publish_root(root, key, false));
        assert!(!held.activity_is_current(key, call, fresh_root.epoch));
        assert!(held.activity_is_current(pad, call, fresh_pad.epoch));
        assert!(held.publish_pad(live_pad, call, pad, false));
        assert!(!held.activity_is_current(pad, call, fresh_pad.epoch));
    }

    #[test]
    fn w52_talk_release_exhausted_key_cannot_reissue_an_old_epoch() {
        let mut held = Held::new();
        let root_key = "Mouse4";
        let pad_key = "PadR3";
        let call = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        let root = held.replace_root_binding(held.root_generation, Some(root_key)).unwrap();
        let pad = held.pad_generation;
        for key in [root_key, pad_key] {
            let index = KEYS.iter().position(|name| *name == key).unwrap();
            held.keys[index].epoch = u64::MAX - 3;
        }
        assert!(held.publish_root(root, root_key, true));
        assert!(held.publish_pad(pad, call, pad_key, true));
        let root_held = held.state(root_key);
        let pad_held = held.state(pad_key);
        assert_eq!(root_held.epoch, u64::MAX - 2);
        assert_eq!(pad_held.epoch, root_held.epoch);
        assert_eq!(pad_held.pad_call, Some(call));
        assert!(held.publish_root(root, root_key, true));
        assert!(held.publish_pad(pad, call, pad_key, true));
        assert_eq!(held.state(root_key), root_held);
        assert_eq!(held.state(pad_key), pad_held);
        assert!(held.publish_root(root, root_key, false));
        assert!(held.publish_pad(pad, call, pad_key, false));
        assert_eq!(held.state(root_key).epoch, u64::MAX - 1);
        assert_eq!(held.state(pad_key).epoch, u64::MAX - 1);

        let terminal = KeyState { epoch: u64::MAX, ..UP };
        for _ in 0..3 {
            assert!(!held.publish_root(root, root_key, true));
            assert!(!held.publish_pad(pad, call, pad_key, true));
            assert_eq!(held.state(root_key), terminal);
            assert_eq!(held.state(pad_key), terminal);
        }
        assert!(released_markers(&held, root_key, false, &[(root_held.epoch, 1), (1, 2)]).is_empty());
        held.reset();
        assert_eq!(held.state(root_key), terminal);
        assert_eq!(held.state(pad_key), terminal);

        // Also land exactly on exhaustion from a still-held key. The release
        // succeeds and neither a queued last-frame marker nor a re-press does.
        let mut at_release = Held::new();
        let root = at_release.replace_root_binding(at_release.root_generation, Some(root_key)).unwrap();
        let index = KEYS.iter().position(|name| *name == root_key).unwrap();
        at_release.keys[index].epoch = u64::MAX - 2;
        assert!(at_release.publish_root(root, root_key, true));
        let last = at_release.state(root_key).epoch;
        assert_eq!(last, u64::MAX - 1);
        assert!(at_release.publish_root(root, root_key, false));
        assert_eq!(at_release.state(root_key), terminal);
        assert!(!at_release.publish_root(root, root_key, true));
        assert!(released_markers(&at_release, root_key, false, &[(last, 3)]).is_empty());
    }

    #[test]
    fn w52_talk_release_retired_adapter_generation_cannot_wrap_or_rebind() {
        let mut held = Held::new();
        let root_key = "Mouse4";
        let pad_key = "PadR3";
        let call = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        held.root_generation = u64::MAX - 2;
        held.pad_generation = u64::MAX - 1;
        let root = held.replace_root_binding(held.root_generation, Some(root_key)).unwrap();
        let pad = held.pad_generation;
        assert_eq!(root, u64::MAX - 1);
        assert!(held.publish_root(root, root_key, true));
        assert!(held.publish_pad(pad, call, pad_key, true));

        assert_eq!(held.replace_root_binding(root, Some(root_key)), None);
        assert!(!held.state(root_key).down);
        assert!(held.state(pad_key).down);
        held.retire_pad();
        assert!(!held.state(pad_key).down);
        assert!(held.state(pad_key).pad_call.is_none());

        for _ in 0..2 {
            held.reset();
            assert_eq!(held.root_generation, u64::MAX);
            assert_eq!(held.pad_generation, u64::MAX);
            for stale in [0, 1, u64::MAX - 1, u64::MAX] {
                assert_eq!(held.replace_root_binding(stale, Some(root_key)), None);
                assert!(!held.publish_root(stale, root_key, true));
                assert!(!held.publish_pad(stale, call, pad_key, true));
            }
        }
    }

    #[test]
    fn m57c_stale_root_rebind_and_key_edges_cannot_retire_reacquired_binding() {
        let first = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        let next = PadCall { generation: 10, target: PadTarget::Room { group: 1, room: 2 }, ..first };
        let mut held = Held::new();
        let original = held.replace_root_binding(held.root_generation, Some("V")).unwrap();
        assert!(held.publish_root(original, "V", true));
        let departed = held.state("V");
        assert!(held.activity_is_current("V", first, departed.epoch));

        held.reset(); // the voice actor retires its source epochs on a call cut
        let sampled_before_menu = held.root_generation;
        held.retire_root(); // focus lost to the system menu after the producer sampled
        let other = held.replace_root_binding(held.root_generation, Some("F20")).unwrap();
        assert!(!held.publish_root(other, "V", true), "old key is not the new binding");
        assert!(held.publish_root(other, "F20", true));
        let rebound_key = held.state("F20");

        let current = held.replace_root_binding(other, Some("V")).unwrap();
        assert!(!held.state("F20").down, "a successful rebind retires the previously held key");
        assert!(!held.state("V").down && !held.activity_is_current("V", next, departed.epoch));
        assert!(held.publish_root(current, "V", true)); // adapter observes a fresh physical press
        let fresh = held.state("V");
        assert_ne!(fresh.epoch, departed.epoch);
        assert!(held.activity_is_current("V", next, fresh.epoch));
        assert!(!held.activity_is_current("F20", next, rebound_key.epoch));

        for old in [original, sampled_before_menu, other] {
            // A pending old compare-and-replace carries its sampled lease, not
            // the current one. It must neither install a key nor clear ours.
            assert_eq!(held.replace_root_binding(old, Some("V")), None);
            assert_eq!(held.replace_root_binding(old, None), None);
            assert!(!held.publish_root(old, "V", true), "old repeat must not publish");
            assert!(!held.publish_root(old, "V", false), "late release must not close the new hold");
            assert_eq!(held.root_generation, current);
            assert_eq!(held.state("V"), fresh);
        }
        assert!(held.publish_root(current, "V", true));
        assert_eq!(held.state("V"), fresh, "same-lease duplicate is not a new authorization");
        assert!(held.publish_root(current, "V", false));
        assert!(!held.activity_is_current("V", next, fresh.epoch));
        assert!(held.publish_root(current, "V", true));
        assert!(held.activity_is_current("V", next, held.state("V").epoch));
    }

    #[test]
    fn m57c_rejected_root_rebind_does_not_cut_either_held_source() {
        let call = PadCall { owner: 7, epoch: 8, generation: 9, target: PadTarget::Friend(42) };
        let mut held = Held::new();
        let root = held.replace_root_binding(held.root_generation, Some("V")).unwrap();
        let pad = held.pad_generation;
        assert!(held.publish_root(root, "V", true));
        assert!(held.publish_pad(pad, call, "PadR3", true));
        let (root_edge, pad_edge) = (held.state("V"), held.state("PadR3"));

        // Navigation, pad-owned binding, and an invalid name each reject
        // atomically; none may orphan a valid press or consume its release.
        for refused in ["Tab", "PadR3", "not-a-key"] {
            assert_eq!(held.replace_root_binding(root, Some(refused)), None);
            assert_eq!(held.root_generation, root);
            assert_eq!(held.pad_generation, pad);
            assert_eq!(held.state("V"), root_edge);
            assert_eq!(held.state("PadR3"), pad_edge);
        }
        assert!(held.publish_root(root, "V", false));
        assert!(!held.activity_is_current("V", call, root_edge.epoch));
        assert!(held.activity_is_current("PadR3", call, pad_edge.epoch));

        let cleared = held.replace_root_binding(root, None).unwrap();
        assert!(!held.publish_root(cleared, "V", true), "an explicit clear does revoke root");
        assert_eq!(held.state("PadR3"), pad_edge, "root clear may not retire the pad lease");
        assert!(held.publish_pad(pad, call, "PadR3", false));
        assert!(!held.activity_is_current("PadR3", call, pad_edge.epoch));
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
