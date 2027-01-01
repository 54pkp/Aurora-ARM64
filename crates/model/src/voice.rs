// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SteamInRust contributors
// Ported from madonchik123/SteamInRust at 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8.
// Full MIT notice is distributed with the voice integration (J0).

//! Voice chat: who's in a call, what you've muted, and your audio settings.

use crate::SteamId;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Who or what a call is with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallTarget {
    Friend(SteamId),
    Room { group: u64, room: u64 },
}

/// Identity of the authenticated connection that supplied a voice input.
///
/// Epochs are assigned by the session owner, not derived from the account:
/// reauthenticating the same Steam account must still change the epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceSessionScope {
    pub account: SteamId,
    pub epoch: u64,
}

/// The exact incoming private call observed by the user. Volatile and
/// never reused, even for a second invitation from the same friend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceInviteTicket {
    pub session: VoiceSessionScope,
    pub peer: SteamId,
    pub voice_chat: u64,
    pub generation: u64,
}

impl VoiceInviteTicket {
    pub fn identifies(self, session: VoiceSessionScope) -> bool {
        self.session == session && session.account != 0 && session.epoch != 0
            && self.peer != 0 && self.peer != session.account
            && self.voice_chat != 0 && self.generation != 0
    }
}

/// A room admission observed at the explicit listening-consent UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceRoomTicket {
    pub session: VoiceSessionScope,
    pub group: u64,
    pub room: u64,
    pub lease: u64,
}

impl VoiceRoomTicket {
    pub fn identifies(self, session: VoiceSessionScope) -> bool {
        session == self.session && session.account != 0 && session.epoch != 0
            && self.group != 0 && self.room != 0 && self.lease != 0
    }

    pub fn target(self) -> CallTarget {
        CallTarget::Room { group: self.group, room: self.room }
    }
}

/// A particular call within an authenticated connection. Never persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceCallScope {
    pub session: VoiceSessionScope,
    pub generation: u64,
    pub target: CallTarget,
}

/// How far along a call is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallPhase {
    /// Setting up the audio connection.
    #[default]
    Connecting,
    /// Waiting for the friend to pick up.
    Ringing,
    InCall,
    /// Already admitted, but the media path is not usable yet.
    Reconnecting,
}

/// Transient local speech evidence from the actor's validated PTT sample.
/// None of these fields is a permission to open or transmit microphone audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoicePttActivity {
    pub call: VoiceCallScope,
    pub capture_revision: u64,
    pub key: &'static str,
    pub key_epoch: u64,
}

/// Someone in a call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Participant {
    pub steam_id: SteamId,
    /// Current actor-issued member stream binding; zero until verified.
    pub stream_revision: u64,
    pub talking: bool,
    /// Only the local participant can carry this sample; remote activity is independent.
    pub local_ptt_activity: Option<VoicePttActivity>,
    /// They muted their microphone.
    pub muted: bool,
    /// They turned their sound off.
    pub deaf: bool,
    /// They joined without a microphone.
    pub no_mic: bool,
}

/// The call you're in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub target: CallTarget,
    pub phase: CallPhase,
    /// Everyone in it, you included.
    pub people: Vec<Participant>,
    pub muted: bool,
    pub deaf: bool,
    /// Why you can't be heard, if the microphone didn't open.
    pub mic_problem: Option<String>,
    /// Why you can't hear, if the speakers didn't open.
    pub speaker_problem: Option<String>,
}

/// Calls and who's ringing you.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceState {
    pub call: Option<Call>,
    /// Friends calling you right now.
    pub incoming: Vec<SteamId>,
    /// Authoritative invitation instances; bare friend IDs are display only.
    pub incoming_tickets: Vec<VoiceInviteTicket>,
}

/// A microphone or speaker to choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
}

/// Why a call ended, when it's worth telling you.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEnd {
    /// You hung up, or everyone left.
    Finished,
    Declined,
    NoAnswer,
    Failed(String),
}

/// Preferred voice transmission threshold; not noise or echo cancellation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VoiceGateLevel {
    #[default]
    Off,
    Low,
    Medium,
    High,
}

/// A single edit against the settings and call observed by this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceSettingsTicket {
    pub session: VoiceSessionScope,
    pub call: Option<VoiceCallScope>,
    pub revision: u64,
    pub request: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VoiceSettingsChange {
    Input(Option<String>),
    Output(Option<String>),
    InputGain(f32),
    /// The capture revision is a stale-intent fence, never permission to record.
    NoiseGate { level: VoiceGateLevel, capture: Option<u64> },
    AutoGain { enabled: bool, capture: Option<u64> },
    /// Ephemeral processing selection, not microphone permission or a saved preference.
    NoiseSuppression { enabled: bool, scope: VoiceDuplexScope },
    EchoCancellation { enabled: bool, scope: VoiceDuplexScope },
    OutputGain(f32),
    PushToTalk(bool),
    PushToTalkKey(String),
    PersonGain { who: SteamId, stream_revision: u64, gain: f32 },
    PersonMute { who: SteamId, stream_revision: u64, muted: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceSettingsOutcome {
    Applied,
    /// Preference only, not proof that a device stream is open.
    Preference,
    /// Current capture configuration confirmed, not proof of processed PCM.
    SelectedForCapture,
    Stale,
    Unavailable,
    Invalid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VoiceSettingsReceipt {
    pub ticket: VoiceSettingsTicket,
    pub change: VoiceSettingsChange,
    pub outcome: VoiceSettingsOutcome,
}

/// Volatile endpoint state, independent for each direction. A listed device
/// is not evidence of an open playback stream or permission to capture.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceDeviceReadback {
    pub pending: Option<(VoiceSettingsTicket, Option<String>)>,
    pub receipt: Option<VoiceSettingsReceipt>,
    /// A current call's graph-confirmed endpoint, never a saved preference.
    pub verified_route: Option<(VoiceCallScope, String)>,
}

/// An exact actor-observed stream/route identity. Capture revision alone
/// does not distinguish a new physical PTT press or a replaced endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceDuplexScope {
    pub call: VoiceCallScope,
    pub capture: u64,
    pub stream: u64,
}

/// Volatile settings projection of the real engine readback. The selected
/// flags are not evidence of effects; the applied flags require actual frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceDuplexReadback {
    pub scope: VoiceDuplexScope,
    pub noise_selected: bool,
    pub echo_selected: bool,
    pub noise_applied: bool,
    pub echo_applied: bool,
    pub sampled_at: std::time::Instant,
    pub sampled_wall: std::time::SystemTime,
}

impl VoiceDuplexReadback {
    pub fn fresh_at(self, now: std::time::Instant, wall: std::time::SystemTime) -> bool {
        let limit = std::time::Duration::from_millis(120);
        let Some(age) = now.checked_duration_since(self.sampled_at) else { return false; };
        let Ok(wall_age) = wall.duration_since(self.sampled_wall) else { return false; };
        age < limit && wall_age < limit && age.abs_diff(wall_age) < std::time::Duration::from_millis(10)
    }
}


/// The ordinary preferences that are accepted into the current actor first
/// and persisted later. No endpoint name, peer ID or device proof is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePersistField { Input, Output, InputGain, OutputGain }

impl VoicePersistField {
    fn index(self) -> usize { self as usize }
    pub fn from_change(change: &VoiceSettingsChange) -> Option<Self> {
        match change {
            VoiceSettingsChange::Input(_) => Some(Self::Input),
            VoiceSettingsChange::Output(_) => Some(Self::Output),
            VoiceSettingsChange::InputGain(_) => Some(Self::InputGain),
            VoiceSettingsChange::OutputGain(_) => Some(Self::OutputGain),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VoicePersistOutcome { Pending, Failed, Saved }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VoicePersistEntry {
    settings_revision: u64,
    write_revision: u64,
    outcome: VoicePersistOutcome,
}

/// A volatile, field-specific projection carried by the existing Settings
/// event. Whole-file writes settle all covered accepted fields at once, but
/// a pending replacement of one field cannot clear another field's failure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VoicePersistenceReadback {
    session: Option<VoiceSessionScope>,
    serial: u64,
    last_result: u64,
    last_result_settings: u64,
    saved_through: u64,
    fields: [Option<VoicePersistEntry>; 4],
}

impl VoicePersistenceReadback {
    pub fn stage(&mut self, session: VoiceSessionScope, field: VoicePersistField,
        settings_revision: u64, write_revision: u64) {
        if session.account == 0 || session.epoch == 0 || settings_revision == 0 || write_revision == 0 { return; }
        if self.session != Some(session) {
            *self = Self { session: Some(session), ..Self::default() };
        }
        let slot = &mut self.fields[field.index()];
        if slot.is_some_and(|old| old.write_revision >= write_revision || old.settings_revision >= settings_revision) {
            return;
        }
        let Some(serial) = self.serial.checked_add(1) else { return; };
        *slot = Some(VoicePersistEntry { settings_revision, write_revision, outcome: VoicePersistOutcome::Pending });
        self.serial = serial;
    }

    /// Returns whether the visible projection changed. Called only by the
    /// actor from an eligible actual storage attempt, not a skipped write.
    pub fn settle(&mut self, session: VoiceSessionScope, write_revision: u64,
        settings_revision: u64, saved: bool) -> bool {
        if self.session != Some(session) || write_revision == 0 || write_revision < self.last_result { return false; }
        let Some(serial) = self.serial.checked_add(1) else { return false; };
        let mut changed = false;
        for entry in self.fields.iter_mut().flatten() {
            if entry.write_revision > write_revision || entry.settings_revision > settings_revision
                || entry.outcome == VoicePersistOutcome::Saved { continue; }
            let outcome = if saved { VoicePersistOutcome::Saved } else { VoicePersistOutcome::Failed };
            if entry.outcome != outcome {
                entry.outcome = outcome;
                changed = true;
            }
        }
        // The store replaces the whole preference file. Only an actual successful
        // write certifies earlier gains; a later edit or failed retry alone does not.
        if changed || write_revision > self.last_result || (saved && write_revision > self.saved_through) {
            self.last_result = write_revision;
            self.last_result_settings = settings_revision;
            if saved { self.saved_through = write_revision; }
            self.serial = serial;
            return true;
        }
        false
    }

    pub fn failed(&self, session: VoiceSessionScope, settings_revision: u64, field: VoicePersistField) -> bool {
        self.session == Some(session) && session.account != 0 && session.epoch != 0
            && self.fields[field.index()].is_some_and(|entry|
                entry.settings_revision <= settings_revision && entry.outcome == VoicePersistOutcome::Failed)
    }

    /// Merge this projection alone. A delayed Settings snapshot or a retired
    /// actor cannot undo a newer failure, replacement, or successful write.
    pub fn merge_current(self, prior: Self, session: VoiceSessionScope) -> Self {
        let incoming = (self.session == Some(session)).then_some(self);
        let previous = (prior.session == Some(session)).then_some(prior);
        match (incoming, previous) {
            (Some(next), Some(old)) if next.serial <= old.serial => old,
            (Some(next), _) => next,
            (None, Some(old)) => old,
            _ => Self::default(),
        }
    }
}

/// Exact worker-applied gains in the active call; never serialize peer identities
/// or infer a successful write from the instantaneous mixer value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceMemberGainWrites {
    call: Option<VoiceCallScope>,
    // steam id -> (worker stream, settings revision, whole-file write revision)
    members: HashMap<SteamId, (u64, u64, u64)>,
}

/// Actor readback travels with the existing Settings event, never on disk.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceSettingsReadback {
    pub session: Option<VoiceSessionScope>,
    pub revision: u64,
    pub receipt: Option<VoiceSettingsReceipt>,
    pub persistence: VoicePersistenceReadback,
    pub member_gain_writes: VoiceMemberGainWrites,
    /// Only the original actor/worker response may certify these preferences
    /// as configured in a particular engine. This does not certify capture.
    pub processing_applied: Option<(VoiceCallScope, u64, VoiceGateLevel, bool)>,
    pub processing_pending: Option<VoiceSettingsTicket>,
    /// Only the exact currently authorized, physically opened capture.
    /// Retain the stream counter even after retirement so a delayed old
    /// settings event cannot resurrect the selection.
    pub duplex_stream: u64,
    pub duplex: Option<VoiceDuplexReadback>,
    /// Missing while a fresh enumeration is still in flight or unavailable.
    pub inventory_revision: Option<u64>,
    pub input_device: VoiceDeviceReadback,
    pub output_device: VoiceDeviceReadback,
    /// Exact current call and synchronous capture revision. A confirmation
    /// displayed before loss, revoke or route changes may not grant later.
    pub capture: Option<(VoiceCallScope, u64)>,
}

impl VoiceSettingsReadback {
    pub fn stage_member_gain(&mut self, call: VoiceCallScope, who: SteamId, stream: u64, write: u64,
        is_current: impl Fn(SteamId, u64) -> bool) {
        if self.session != Some(call.session) || call.session.account == 0 || call.session.epoch == 0
            || call.generation == 0 || who == 0 || who == call.session.account
            || stream == 0 || self.revision == 0 || write == 0 || !is_current(who, stream) { return; }
        if self.persistence.session != Some(call.session) {
            self.persistence = VoicePersistenceReadback { session: Some(call.session), ..Default::default() };
        }
        let writes = &mut self.member_gain_writes;
        if writes.call != Some(call) {
            writes.members.clear();
            writes.call = Some(call);
        }
        // Bound by the current worker-backed roster, not the lifetime number of people seen.
        writes.members.retain(|&id, (rev, _, _)| is_current(id, *rev));
        if writes.members.get(&who).is_none_or(|&(_, ui, disk)| ui < self.revision && disk < write) {
            writes.members.insert(who, (stream, self.revision, write));
        }
    }

    /// Use the monotonically merged storage receipts, even if an older Settings
    /// snapshot arrives after a later successful write. Equal names are never identity.
    pub fn member_gain_not_saved(&self, call: VoiceCallScope, who: SteamId, stream: u64) -> bool {
        let p = &self.persistence;
        self.session == Some(call.session) && p.session == Some(call.session)
            && self.member_gain_writes.call == Some(call) && stream != 0
            && self.member_gain_writes.members.get(&who).is_some_and(|&(rev, ui, disk)|
                rev == stream && ui <= self.revision && ui <= p.last_result_settings
                    && disk > p.saved_through && disk <= p.last_result)
    }

    pub fn device(&self, input: bool) -> &VoiceDeviceReadback {
        if input { &self.input_device } else { &self.output_device }
    }

    pub fn device_mut(&mut self, input: bool) -> &mut VoiceDeviceReadback {
        if input { &mut self.input_device } else { &mut self.output_device }
    }
}

/// Your voice chat settings. Saved on this computer, like Steam's.
///
/// These preferences are not consent to microphone capture. The call machine
/// keeps that consent in memory, tied to a single authenticated call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSettings {
    /// `None` follows the system's default.
    pub input: Option<String>,
    pub output: Option<String>,
    /// 1.0 is normal; up to 4.0.
    pub input_volume: f32,
    pub output_volume: f32,
    pub noise_gate: VoiceGateLevel,
    pub auto_gain_control: bool,
    pub push_to_talk: bool,
    /// The key's name (see `voice::ptt::KEYS`).
    pub push_to_talk_key: String,
    /// Volume per person, when it isn't the normal 1.0.
    pub people: HashMap<SteamId, f32>,
    /// Local playback mute never overwrites the saved gain.
    pub people_muted: HashSet<SteamId>,
    #[serde(skip)]
    pub readback: VoiceSettingsReadback,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self { input: None, output: None, input_volume: 1.0, output_volume: 1.0, noise_gate: VoiceGateLevel::Off, auto_gain_control: false, push_to_talk: false, push_to_talk_key: "Mouse4".into(), people: HashMap::new(), people_muted: HashSet::new(), readback: VoiceSettingsReadback::default() }
    }
}

impl VoiceSettings {
    pub fn volume_of(&self, who: SteamId) -> f32 {
        self.people.get(&who).copied().unwrap_or(1.0)
    }

    /// Whether this participant's local playback is muted, independently of gain.
    pub fn muted_for_me(&self, who: SteamId) -> bool {
        self.people_muted.contains(&who)
    }

    /// Set gain without modifying independent playback mute.
    pub fn set_volume(&mut self, who: SteamId, volume: f32) {
        let v = volume.clamp(0.0, 4.0);
        if (v - 1.0).abs() < 0.005 {
            self.people.remove(&who);
        } else {
            self.people.insert(who, v);
        }
    }
}

/// Something to do with voice chat.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceOp {
    CallFriend(SteamId),
    JoinRoom { group: u64, room: u64 },
    /// Pick up a friend's call.
    Accept(VoiceInviteTicket),
    Decline(VoiceInviteTicket),
    /// Hang up, or leave the channel.
    Leave,
    SetMuted(bool),
    GrantMicrophone { capture_revision: u64 },
    SetDeaf(bool),
    SetPersonVolume(SteamId, f32),
    SetSettings(VoiceSettings),
    ChangeSettings { ticket: VoiceSettingsTicket, change: VoiceSettingsChange },
    /// List microphones and speakers (answers with [`VoiceEvent::Devices`]).
    ListDevices,
}

/// What voice chat tells the app.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    State(VoiceState),
    Ended(CallEnd),
    Settings(VoiceSettings),
    Devices { inputs: Vec<AudioDevice>, outputs: Vec<AudioDevice> },
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn w52_voice_persistence_scoped_projection_rejects_late_results_and_snapshots() {
        use VoicePersistField::*;
        let session = VoiceSessionScope { account: 7, epoch: 11 };
        let next = VoiceSessionScope { account: 7, epoch: 12 };
        let mut p = VoicePersistenceReadback::default();
        p.stage(session, Input, 1, 1);
        let pending = p;
        assert!(p.settle(session, 1, 1, false));
        let failed = p;
        assert!(p.failed(session, 1, Input));
        assert!(!p.failed(session, 0, Input));
        assert!(!p.failed(next, 1, Input));
        assert_eq!(pending.merge_current(failed, session), failed);
        p.stage(session, Output, 2, 2);
        assert!(p.failed(session, 2, Input));
        assert!(!p.failed(session, 2, Output));
        p.stage(session, Input, 3, 3);
        assert!(!p.failed(session, 3, Input));
        assert!(p.settle(session, 2, 2, false));
        assert!(!p.failed(session, 3, Input));
        assert!(p.failed(session, 3, Output));
        assert!(p.settle(session, 3, 3, true));
        assert!(!p.failed(session, 3, Input));
        assert!(!p.failed(session, 3, Output));
        assert!(!p.settle(session, 1, 1, false));
        assert!(!p.settle(session, 3, 3, false));
        assert_eq!(failed.merge_current(p, session), p);
        assert_eq!(failed.merge_current(Default::default(), next), Default::default());
        let mut replacement = VoicePersistenceReadback::default();
        replacement.stage(next, InputGain, 1, 1);
        assert!(!replacement.settle(session, 200, 200, false));
        assert_eq!(p.merge_current(replacement, next), replacement);
        let mut settings = VoiceSettings::default();
        settings.readback.persistence = failed;
        let bytes = serde_json::to_vec(&settings).unwrap();
        let restored: VoiceSettings = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored.readback.persistence, Default::default());
    }

    #[test]
    fn m45v_member_gain_write_result_belongs_to_exact_worker_and_covered_revision() {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let call = VoiceCallScope { session, generation: 9, target: CallTarget::Room { group: 1, room: 2 } };
        let mut rb = VoiceSettingsReadback { session: Some(session), revision: 1, ..Default::default() };
        let live = |id, stream| [(11, 10), (12, 11)].contains(&(id, stream));
        rb.stage_member_gain(call, 11, 10, 1, live);
        rb.revision = 2;
        rb.stage_member_gain(call, 12, 11, 2, live);
        assert!(rb.persistence.settle(session, 1, 1, false));
        assert!(rb.member_gain_not_saved(call, 11, 10));
        assert!(!rb.member_gain_not_saved(call, 12, 11));
        assert!(rb.persistence.settle(session, 2, 2, false));
        assert!(rb.member_gain_not_saved(call, 12, 11));
        let old = rb.clone();
        rb.revision = 3;
        rb.stage_member_gain(call, 11, 10, 3, live);
        assert!(!rb.member_gain_not_saved(call, 11, 10));
        assert!(rb.member_gain_not_saved(call, 12, 11), "a retry isn't a disk receipt for anybody");
        assert!(!rb.member_gain_not_saved(call, 12, 42));
        assert!(!rb.member_gain_not_saved(VoiceCallScope { generation: 10, ..call }, 12, 11));
        assert!(!rb.member_gain_not_saved(VoiceCallScope { session: VoiceSessionScope { account: 8, ..session }, ..call }, 12, 11));
        assert!(rb.persistence.settle(session, 3, 3, true));
        assert!(!rb.member_gain_not_saved(call, 11, 10) && !rb.member_gain_not_saved(call, 12, 11));
        assert!(!rb.persistence.settle(session, 1, 1, false));
        let mut late = old;
        late.persistence = late.persistence.merge_current(rb.persistence, session);
        assert!(!late.member_gain_not_saved(call, 11, 10) && !late.member_gain_not_saved(call, 12, 11));
    }

    #[test]
    fn the_normal_volume_isnt_stored() {
        let mut s = VoiceSettings::default();
        s.set_volume(7, 2.5);
        assert_eq!(s.volume_of(7), 2.5);
        s.set_volume(7, 1.0);
        assert!(s.people.is_empty());
        assert_eq!(s.volume_of(7), 1.0);
    }

    #[test]
    fn volume_stays_in_range() {
        let mut s = VoiceSettings::default();
        s.set_volume(1, 9.0);
        s.set_volume(2, -1.0);
        assert_eq!((s.volume_of(1), s.volume_of(2)), (4.0, 0.0));
    }

    #[test]
    fn ui_w15_voice_independent_local_mute_keeps_gain() {
        let mut settings = VoiceSettings::default();
        settings.set_volume(71, 2.75);
        settings.people_muted.insert(71);
        assert!(settings.muted_for_me(71));
        assert_eq!(settings.volume_of(71), 2.75);
        settings.set_volume(71, 0.0);
        assert!(settings.muted_for_me(71));
        settings.people_muted.remove(&71);
        assert_eq!(settings.volume_of(71), 0.0);
        assert!(!settings.muted_for_me(71));
    }

    #[test]
    fn old_saved_settings_still_load() {
        use serde::de::value::{Error, MapDeserializer};
        let old = MapDeserializer::<_, Error>::new([("push_to_talk", true)].into_iter());
        let s = VoiceSettings::deserialize(old).unwrap();
        assert_eq!(s.noise_gate, VoiceGateLevel::Off);
        assert!(!s.auto_gain_control);
        assert!(s.push_to_talk);
        assert_eq!(s.output_volume, 1.0);
        assert_eq!(s.push_to_talk_key, "Mouse4");
    }
}
