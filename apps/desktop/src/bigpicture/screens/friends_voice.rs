// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SteamInRust contributors
// Adapted from SteamInRust apps/desktop/src/builtin/friends_voice.rs,
// revision 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8 (MIT).
// The integrated voice crate carries the complete MIT notice (J0).

//! Native, scrollable friend voice controls, also shared by group voice.
//! No request, device enumeration, or microphone authorization on page entry.
use super::{BigPicture, Frame, Id, Rect, Ui, pos2, vec2, steam_views_scale};
use crate::bigpicture::steam_ui::primitives::sp_row_action;
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::paint;
use i18n::t;
use model::{Relationship, SteamId};
use model::voice::{AudioDevice, Call, CallEnd, CallPhase, CallTarget, VoiceCallScope, VoiceOp,
    VoiceRoomTicket, VoiceSessionScope, VoiceSettings};
use client::{Command, State};
use ui::widgets as w;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum View {
    Friend(Option<SteamId>),
    Group(u64),
}

impl View {
    fn includes(self, target: CallTarget) -> bool {
        match (self, target) {
            (Self::Friend(None), CallTarget::Friend(_)) => true,
            (Self::Friend(Some(id)), CallTarget::Friend(peer)) => id == peer,
            (Self::Group(id), CallTarget::Room { group, .. }) => id == group,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Confirm {
    Start(CallTarget),
    JoinRoom(VoiceRoomTicket),
    Accept(SteamId),
    Microphone(VoiceCallScope),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    view: View,
    session: VoiceSessionScope,
    action: Confirm,
    visit: u64,
    armed_frame: u64,
    seen_frame: u64,
    origin: Id,
}

impl Pending {
    fn valid(self, view: View, session: Option<VoiceSessionScope>, visit: u64, frame: u64) -> bool {
        self.view == view && Some(self.session) == session && self.visit == visit
            && (frame == self.seen_frame || frame == self.seen_frame.saturating_add(1))
    }

    fn accept(self, frame: u64) -> bool { frame > self.armed_frame }
}

enum Intent {
    Confirmed(Confirm),
    Decline(SteamId),
    Scoped(VoiceCallScope, VoiceOp),
    Settings(VoiceSettings),
    Devices,
}

fn session_scope(state: &State) -> Option<VoiceSessionScope> {
    state.voice_session_scope.filter(|scope|
        state.online() && state.steam_id != 0 && scope.account == state.steam_id)
}

fn call_scope(state: &State) -> Option<VoiceCallScope> {
    let call = state.voice.call.as_ref()?;
    let session = session_scope(state)?;
    state.voice_call_scope.filter(|scope| scope.session == session && scope.target == call.target)
}

fn is_friend(state: &State, id: SteamId) -> bool {
    id != 0 && id != state.steam_id && state.friends.get(&id) == Some(&Relationship::Friend)
}

fn can_start(state: &State, target: CallTarget) -> bool {
    state.voice.call.is_none() && target_allowed(state, target)
        && !matches!(target, CallTarget::Friend(id) if state.voice.incoming.contains(&id))
}

fn target_allowed(state: &State, target: CallTarget) -> bool {
    match target {
        CallTarget::Friend(id) => is_friend(state, id),
        CallTarget::Room { group, room } => super::group_voice::has_unique_room(state, group, room),
    }
}

fn fresh_snapshot(expected: VoiceSessionScope, live: Option<VoiceSessionScope>,
    expected_call: VoiceCallScope, current_call: Option<VoiceCallScope>) -> bool {
    Some(expected) == live && expected_call.session == expected && Some(expected_call) == current_call
}

fn may_grant(expected: VoiceSessionScope, live: Option<VoiceSessionScope>,
    selected: VoiceCallScope, current: Option<VoiceCallScope>, phase: CallPhase, muted: bool) -> bool {
    fresh_snapshot(expected, live, selected, current) && phase == CallPhase::InCall && muted
}

// Invoked only for one activated row. Re-read the authoritative owner, call,
// friend/channel membership and participant rather than trusting old row text.
fn current_room_ticket(state: &State, client: &client::Client, ticket: VoiceRoomTicket) -> bool {
    session_scope(state) == Some(ticket.session)
        && target_allowed(state, ticket.target())
        && client.voice_room_ticket(ticket.session, ticket.group, ticket.room) == Some(ticket)
}

fn route(state: &State, expected: VoiceSessionScope, intent: Intent,
    live_room: impl Fn(VoiceRoomTicket) -> bool) -> Option<Command> {
    let session = session_scope(state)?;
    if session != expected { return None; }
    let out = match intent {
        Intent::Confirmed(Confirm::Start(CallTarget::Friend(id)))
            if can_start(state, CallTarget::Friend(id)) =>
            Command::VoiceSessionScoped(session, VoiceOp::CallFriend(id)),
        Intent::Confirmed(Confirm::JoinRoom(ticket)) if ticket.identifies(session)
            && can_start(state, ticket.target()) && live_room(ticket) =>
            Command::VoiceRoomJoinScoped(ticket),
        Intent::Confirmed(Confirm::Accept(id)) if state.voice.call.is_none()
            && is_friend(state, id) && state.voice.incoming.contains(&id) =>
            Command::VoiceSessionScoped(session, VoiceOp::Accept(id)),
        Intent::Decline(id) if id != 0 && id != state.steam_id && state.voice.incoming.contains(&id) =>
            Command::VoiceSessionScoped(session, VoiceOp::Decline(id)),
        Intent::Confirmed(Confirm::Microphone(scope)) => {
            let call = state.voice.call.as_ref()?;
            if !may_grant(expected, Some(session), scope, call_scope(state), call.phase, call.muted)
                || !target_allowed(state, scope.target) { return None; }
            // Unmute can never be produced as a toggle, setting, or unscoped op.
            Command::VoiceScoped(scope, VoiceOp::SetMuted(false))
        }
        Intent::Scoped(scope, op) => {
            if !fresh_snapshot(expected, Some(session), scope, call_scope(state)) { return None; }
            let call = state.voice.call.as_ref()?;
            let valid = match &op {
                VoiceOp::Leave | VoiceOp::SetMuted(true) => true,
                VoiceOp::SetDeaf(_) => call.phase == CallPhase::InCall,
                VoiceOp::SetPersonVolume(id, value) => call.phase == CallPhase::InCall
                    && *id != state.steam_id && *id != 0
                    && call.people.iter().any(|person| person.steam_id == *id)
                    && value.is_finite() && (0.0..=4.0).contains(value),
                _ => false,
            };
            if !valid { return None; }
            Command::VoiceScoped(scope, op)
        }
        Intent::Settings(settings) if settings_allowed(state, &settings) =>
            Command::VoiceSessionScoped(session, VoiceOp::SetSettings(settings)),
        Intent::Devices => Command::VoiceSessionScoped(session, VoiceOp::ListDevices),
        _ => return None,
    };
    Some(out)
}

fn settings_allowed(state: &State, next: &VoiceSettings) -> bool {
    let old = &state.voice_settings;
    let available = |selected: &Option<String>, input: bool| selected.as_ref().is_none_or(|id|
        state.voice_devices.as_ref().is_some_and(|(ins, outs)|
            (if input { ins } else { outs }).iter().any(|device| &device.id == id)));
    let volume = |v: f32| v.is_finite() && (0.0..=4.0).contains(&v);
    next != old && next.people == old.people
        && (next.input == old.input || (state.voice.call.as_ref().is_none_or(|call| call.muted)
            && available(&next.input, true)))
        && (next.output == old.output || available(&next.output, false))
        && (next.push_to_talk_key == old.push_to_talk_key
            || client::voice::ptt::known(&next.push_to_talk_key))
        && (!next.push_to_talk || client::voice::ptt::known(&next.push_to_talk_key))
        && volume(next.input_volume) && volume(next.output_volume)
}

fn voice_id(key: impl std::hash::Hash + std::fmt::Debug) -> Id { Id::unique(("bp-voice", key)) }

struct Panel {
    left: f32,
    width: f32,
    y: f32,
    scale: f32,
}

impl Panel {
    fn new(bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32) -> Self {
        let scale = steam_views_scale(bp, ui, f);
        let pad = f.pad.min(f.view.width() * 0.08);
        Self { left: f.view.left() + pad, width: (f.view.width() - 2.0 * pad).max(1.0),
            y: top + 12.0 * scale, scale }
    }

    fn text(&mut self, ui: &Ui, label: &str, heading: bool) {
        let size = if heading { 24.0 } else { 17.0 };
        paint::line(ui.painter(), pos2(self.left, self.y + 7.0 * self.scale),
            egui::Align2::LEFT_TOP, label,
            if heading { w::font_bold(size * self.scale) } else { w::font_medium(size * self.scale) },
            if heading { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_11 }, self.width);
        self.y += (size + 22.0) * self.scale;
    }

    fn row(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, danger: bool, enabled: bool) -> bool {
        let height = ((if detail.is_some() { 74.0 } else { 56.0 }) * self.scale)
            .max(paint::MIN_HIT_TARGET_PX);
        let rect = Rect::from_min_size(pos2(self.left, self.y), vec2(self.width, height));
        self.y += height + 5.0 * self.scale;
        if enabled && ui.is_enabled() {
            sp_row_action(ui, &mut bp.focus, id, rect, ui.clip_rect(), title, detail, value, danger, self.scale)
                .activated && ui.input(|input| input.raw.focused)
        } else {
            ui.painter().rect_filled(rect, 0.0, SpPalette::GREYNEUTRAL_5);
            paint::line(ui.painter(), rect.left_center() + vec2(14.0 * self.scale, 0.0),
                egui::Align2::LEFT_CENTER, title, w::font_medium(16.0 * self.scale),
                SpPalette::GREYNEUTRAL_10, (rect.width() - 28.0 * self.scale).max(1.0));
            false
        }
    }
}

fn target_name(state: &State, target: CallTarget) -> String {
    match target {
        CallTarget::Friend(id) if is_friend(state, id) => state.persona(id).display_name(),
        CallTarget::Room { group, room } =>
            state.chat_groups.get(&group).and_then(|g| g.voice_channels().find(|r| r.id == room))
                .map(|r| r.name.clone()).filter(|name| !name.is_empty())
                .unwrap_or_else(|| t!("Voice channel").to_string()),
        _ => t!("Voice chat").to_string(),
    }
}

fn confirm_allowed(state: &State, action: Confirm, live_room: impl Fn(VoiceRoomTicket) -> bool) -> bool {
    match action {
        Confirm::Start(target @ CallTarget::Friend(_)) => can_start(state, target),
        Confirm::Start(CallTarget::Room { .. }) => false,
        Confirm::JoinRoom(ticket) => can_start(state, ticket.target()) && live_room(ticket),
        Confirm::Accept(id) => state.voice.call.is_none() && is_friend(state, id)
            && state.voice.incoming.contains(&id),
        Confirm::Microphone(scope) => state.voice.call.as_ref().is_some_and(|c|
            call_scope(state) == Some(scope) && target_allowed(state, scope.target)
                && c.phase == CallPhase::InCall && c.muted),
    }
}

// One UI visit and one authenticated session. No consent survives page
// departure, disabled content, loss of window focus or a new call generation.
struct Controls {
    view: View,
    session: Option<VoiceSessionScope>,
    frame: u64,
    visit: u64,
    key: Id,
    pending: Option<Pending>,
    intent: Option<Intent>,
    enabled: bool,
}

impl Controls {
    fn new(bp: &BigPicture, ui: &Ui, f: &Frame, view: View) -> Self {
        let frame = ui.ctx().cumulative_frame_nr();
        let visit = bp.page_focus_epoch;
        let key = voice_id("confirmation");
        let enabled = ui.is_enabled() && ui.input(|input| input.raw.focused) && !f.app.demo;
        let session = enabled.then(|| session_scope(&f.app.state)).flatten();
        let previous = ui.ctx().data(|d| d.get_temp::<Pending>(key));
        let mut pending = previous.filter(|p| p.valid(view, session, visit, frame)
            && confirm_allowed(&f.app.state, p.action,
                |ticket| current_room_ticket(&f.app.state, &f.app.client, ticket)));
        if pending.is_none() && previous.is_some_and(|p| p.valid(view, session, visit, frame)
            && matches!(p.action, Confirm::JoinRoom(_))) {
            // An expired consent disappears instead of being rebound to the
            // fresh member lease; explain the rejection in this visit only.
            if let Some(session) = session {
                ui.ctx().data_mut(|d| d.insert_temp(voice_id("room-join-rejected"), (view, session, visit)));
            }
        }
        if let Some(p) = pending.as_mut() { p.seen_frame = frame; }
        Self { view, session, frame, visit, key, pending, intent: None, enabled }
    }

    fn activate(&mut self, bp: &mut BigPicture, origin: Id, action: Confirm) {
        let Some(session) = self.session else { return };
        if self.pending.is_some() || self.intent.is_some() { return; }
        self.pending = Some(Pending { view: self.view, session, action,
            visit: self.visit, armed_frame: self.frame, seen_frame: self.frame, origin });
        bp.preferred = Some(voice_id("confirm-cancel"));
        bp.focus.current = bp.preferred;
    }

    fn choose(&mut self, intent: Intent) {
        if self.session.is_some() && self.pending.is_none() && self.intent.is_none() {
            self.intent = Some(intent);
        }
    }

    fn confirmation(&mut self, panel: &mut Panel, bp: &mut BigPicture, ui: &Ui, f: &Frame) {
        let Some(p) = self.pending else { return };
        let description = match p.action {
            Confirm::Start(target) => {
                panel.text(ui, &target_name(&f.app.state, target), true);
                t!("Start voice in listening mode? Your microphone stays off.")
            }
            Confirm::JoinRoom(ticket) => {
                panel.text(ui, &target_name(&f.app.state, ticket.target()), true);
                t!("Start voice in listening mode? Your microphone stays off.")
            }
            Confirm::Accept(peer) => {
                panel.text(ui, &target_name(&f.app.state, CallTarget::Friend(peer)), true);
                t!("Answer in listening mode? Your microphone stays off.")
            }
            Confirm::Microphone(_) => {
                panel.text(ui, t!("Microphone permission"), true);
                t!("Allow others in this call to hear your microphone?")
            }
        };
        panel.text(ui, description, false);
        let cancel = panel.row(bp, ui, voice_id("confirm-cancel"), t!("Cancel"), None, None, false, true);
        let label = match p.action {
            Confirm::Start(_) | Confirm::JoinRoom(_) => t!("Confirm and start listening"),
            Confirm::Accept(_) => t!("Confirm and answer"),
            Confirm::Microphone(_) => t!("Allow microphone for this call"),
        };
        if cancel {
            self.pending = None;
            bp.preferred = Some(p.origin);
            bp.focus.current = bp.preferred;
        } else if panel.row(bp, ui, voice_id("confirm-apply"), label, None, None, false, true)
            && p.accept(self.frame) {
            self.pending = None;
            self.intent = Some(Intent::Confirmed(p.action));
            bp.preferred = Some(p.origin);
            bp.focus.current = bp.preferred;
        }
    }

    fn finish(self, ui: &Ui, f: &mut Frame) {
        // No automatic action from rendering, returning focus, or settings readback.
        ui.ctx().data_mut(|d| match self.pending {
            Some(p) => { d.insert_temp(self.key, p); }
            None => { d.remove::<Pending>(self.key); }
        });
        if let (true, Some(session), Some(intent)) = (self.enabled, self.session, self.intent) {
            let dispatch_key = voice_id("last-dispatched-frame");
            let dispatched = ui.ctx().data(|d| d.get_temp::<u64>(dispatch_key));
            if dispatched != Some(self.frame) {
                let room_intent = matches!(&intent, Intent::Confirmed(Confirm::JoinRoom(_)));
                let feedback = voice_id("room-join-rejected");
                if let Some(cmd) = route(&f.app.state, session, intent,
                    |ticket| current_room_ticket(&f.app.state, &f.app.client, ticket)) {
                    ui.ctx().data_mut(|d| d.insert_temp(dispatch_key, self.frame));
                    // Stop any old held PTT at the actual authorized dispatch,
                    // without waiting for an asynchronous readback. The native
                    // root adapter still quarantines an old physical down.
                    let revoke_ptt = match &cmd {
                        Command::VoiceScoped(_, VoiceOp::Leave | VoiceOp::SetMuted(_))
                        | Command::VoiceSessionScoped(_, VoiceOp::CallFriend(_) | VoiceOp::Accept(_))
                        | Command::VoiceRoomJoinScoped(_) => true,
                        Command::VoiceSessionScoped(_, VoiceOp::SetSettings(next)) => {
                            let old = &f.app.state.voice_settings;
                            old.push_to_talk != next.push_to_talk || old.push_to_talk_key != next.push_to_talk_key
                                || old.input != next.input
                        }
                        _ => false,
                    };
                    if revoke_ptt { crate::bigpicture::input::reset_voice_ptt(); }
                    match cmd {
                        Command::VoiceRoomJoinScoped(ticket) => {
                            // The final Client queue check compares the very
                            // same ticket; no fallback to bare JoinRoom.
                            let queued = f.app.client.try_join_voice_room(ticket);
                            ui.ctx().data_mut(|d| {
                                if queued { d.remove::<(View, VoiceSessionScope, u64)>(feedback); }
                                else { d.insert_temp(feedback, (self.view, session, self.visit)); }
                            });
                        }
                        other => f.app.client.send(other),
                    }
                    ui.ctx().request_repaint();
                } else if room_intent {
                    ui.ctx().data_mut(|d| d.insert_temp(feedback, (self.view, session, self.visit)));
                }
            }
        }
    }
}

fn render_call(bp: &mut BigPicture, ui: &Ui, f: &Frame, panel: &mut Panel, controls: &mut Controls, call: &Call) {
    let state = &f.app.state;
    panel.text(ui, &target_name(state, call.target), true);
    let phase = match call.phase {
        CallPhase::Connecting => t!("Connecting…"),
        CallPhase::Ringing => t!("Ringing…"),
        CallPhase::InCall => t!("In voice chat"),
    };
    panel.text(ui, phase, false);
    if call.mic_problem.is_some() { panel.text(ui, t!("Microphone unavailable"), false); }
    if call.speaker_problem.is_some() { panel.text(ui, t!("Speakers unavailable"), false); }
    let Some(scope) = call_scope(state).filter(|s| Some(s.session) == controls.session) else {
        panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        return;
    };
    let live = call.phase == CallPhase::InCall;
    let enabled = controls.pending.is_none() && controls.intent.is_none();
    let leave_id = voice_id((scope, "leave"));
    if panel.row(bp, ui, leave_id, t!("Leave voice chat"), None, None, true, enabled) {
        controls.choose(Intent::Scoped(scope, VoiceOp::Leave));
    }
    // Always permit revoke, even with a muted/error readback.
    if panel.row(bp, ui, voice_id((scope, "revoke")), t!("Mute and revoke microphone permission"),
        None, None, true, enabled) {
        controls.choose(Intent::Scoped(scope, VoiceOp::SetMuted(true)));
    }
    if call.muted && live {
        let mic_id = voice_id((scope, "mic"));
        if panel.row(bp, ui, mic_id, t!("Microphone off"), None, Some(t!("Allow microphone")),
            false, enabled && target_allowed(state, call.target)) {
            controls.activate(bp, mic_id, Confirm::Microphone(scope));
        }
    } else if call.muted {
        panel.text(ui, t!("Microphone off"), false);
    } else {
        panel.text(ui, t!("Microphone allowed for this call"), false);
    }
    if live && panel.row(bp, ui, voice_id((scope, "deaf")),
        if call.deaf { t!("Turn sound back on") } else { t!("Deafen") }, None, None, false, enabled) {
        controls.choose(Intent::Scoped(scope, VoiceOp::SetDeaf(!call.deaf)));
    }
    panel.text(ui, t!("People in voice chat"), true);
    let mut seen = std::collections::HashSet::new();
    for person in &call.people {
        let id = person.steam_id;
        if id == 0 || !seen.insert(id) { continue; }
        let own = id == state.steam_id;
        let name = if own { t!("You").to_string() } else { state.persona(id).display_name() };
        let status = if if own { call.deaf } else { person.deaf } { t!("Sound off") }
            else if if own { call.muted } else { person.muted || person.no_mic } { t!("Muted") }
            else if person.talking { t!("Talking") } else { t!("In voice chat") };
        panel.text(ui, &format!("{name} · {status}"), false);
        if own || !live { continue; }
        let volume = sane_volume(state.voice_settings.volume_of(id));
        let value = format!("{:.0}%", volume * 100.0);
        if panel.row(bp, ui, voice_id((scope, id, "volume-up")), t!("Raise volume"), None,
            Some(&value), false, enabled && volume < 4.0) {
            controls.choose(Intent::Scoped(scope, VoiceOp::SetPersonVolume(id, step_volume(volume, 1.0))));
        }
        if panel.row(bp, ui, voice_id((scope, id, "volume-down")), t!("Lower volume"), None,
            Some(&value), false, enabled && volume > 0.0) {
            controls.choose(Intent::Scoped(scope, VoiceOp::SetPersonVolume(id, step_volume(volume, -1.0))));
        }
        if panel.row(bp, ui, voice_id((scope, id, "volume-mute")), if volume > 0.0 {
            t!("Mute for me") } else { t!("Unmute for me") }, None, None, false, enabled) {
            controls.choose(Intent::Scoped(scope, VoiceOp::SetPersonVolume(id, if volume > 0.0 { 0.0 } else { 1.0 })));
        }
    }
}

fn sane_volume(value: f32) -> f32 { if value.is_finite() { value.clamp(0.0, 4.0) } else { 1.0 } }
fn step_volume(value: f32, direction: f32) -> f32 {
    (sane_volume(value) + direction * 0.1).clamp(0.0, 4.0)
}

// System default and the real, deduplicated current provider list only.
// A disconnected selection remains readable but is never a writable option.
fn devices(entries: &[AudioDevice]) -> Vec<(Option<String>, String)> {
    let mut out = vec![(None, t!("System default").to_string())];
    let mut seen = std::collections::HashSet::new();
    for entry in entries {
        if !entry.id.is_empty() && seen.insert(&entry.id) {
            out.push((Some(entry.id.clone()), entry.name.clone()));
        }
    }
    out
}

fn settings_row(bp: &mut BigPicture, ui: &Ui, panel: &mut Panel, scope: VoiceSessionScope,
    key: &'static str, selected: &Option<String>, list: &[AudioDevice], enabled: bool) -> Option<Option<String>> {
    let options = devices(list);
    let selected_index = options.iter().position(|(id, _)| id == selected);
    let label = if key == "input" { t!("Microphone") } else { t!("Speakers or headphones") };
    let current = selected_index.map_or(t!("Not connected"), |i| options[i].1.as_str());
    let next = selected_index.map_or(0, |i| (i + 1) % options.len());
    let change = panel.row(bp, ui, voice_id((scope, key)), label, Some(t!("Select next device")),
        Some(current), false, enabled && (options.len() > 1 || selected_index.is_none()));
    (change && selected_index != Some(next)).then(|| options[next].0.clone())
}

fn settings(bp: &mut BigPicture, ui: &Ui, f: &Frame, panel: &mut Panel, controls: &mut Controls) {
    let Some(session) = controls.session else { return };
    let enabled = controls.pending.is_none() && controls.intent.is_none();
    let state = &f.app.state;
    let s = &state.voice_settings;
    panel.text(ui, t!("Voice settings"), true);
    if panel.row(bp, ui, voice_id((session, "devices")), t!("Look for devices again"), None, None, false, enabled) {
        controls.choose(Intent::Devices);
    }
    if let Some((inputs, outputs)) = state.voice_devices.as_ref() {
        // Revoke first before changing input. Device preference itself grants nothing.
        let muted = state.voice.call.as_ref().is_none_or(|call| call.muted);
        if inputs.is_empty() { panel.text(ui, t!("No microphone devices found"), false); }
        if outputs.is_empty() { panel.text(ui, t!("No output devices found"), false); }
        if let Some(value) = settings_row(bp, ui, panel, session, "input", &s.input, inputs, enabled && muted) {
            let mut next = s.clone(); next.input = value; controls.choose(Intent::Settings(next));
        }
        if !muted { panel.text(ui, t!("Mute before changing microphone"), false); }
        if let Some(value) = settings_row(bp, ui, panel, session, "output", &s.output, outputs, enabled) {
            let mut next = s.clone(); next.output = value; controls.choose(Intent::Settings(next));
        }
    } else {
        panel.text(ui, t!("Device list unavailable. Select refresh to retry."), false);
    }
    for (key, label, volume) in [
        ("input-vol", t!("Microphone volume"), s.input_volume),
        ("output-vol", t!("Voice volume"), s.output_volume),
    ] {
        let volume = sane_volume(volume);
        let shown = format!("{:.0}%", volume * 100.0);
        for (direction, step) in [(t!("Lower volume"), -1.0), (t!("Raise volume"), 1.0)] {
            if panel.row(bp, ui, voice_id((session, key, step > 0.0)), label, Some(direction),
                Some(&shown), false, enabled && if step > 0.0 { volume < 4.0 } else { volume > 0.0 }) {
                let mut next = s.clone();
                if key == "input-vol" { next.input_volume = step_volume(volume, step); }
                else { next.output_volume = step_volume(volume, step); }
                controls.choose(Intent::Settings(next));
            }
        }
    }
    if panel.row(bp, ui, voice_id((session, "ptt")), t!("Push to talk"), None,
        Some(if s.push_to_talk { t!("On") } else { t!("Off") }), false,
        enabled && (s.push_to_talk || client::voice::ptt::known(&s.push_to_talk_key))) {
        let mut next = s.clone(); next.push_to_talk = !next.push_to_talk;
        controls.choose(Intent::Settings(next));
    }
    // Bounded choices only; no device enumeration, global monitor or side
    // effect on entry. Changing the preference is not microphone consent.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    for &key in client::voice::ptt::PAD_KEYS {
        let selected = s.push_to_talk_key == key;
        if panel.row(bp, ui, voice_id((session,"pad-ptt",key)), t!("Push-to-talk key"),
            Some(key), selected.then_some(t!("Selected")), false, enabled && !selected) {
            let mut next=s.clone(); next.push_to_talk_key=key.into();
            controls.choose(Intent::Settings(next));
        }
    }
    {
        let keys: Vec<&str> = client::voice::ptt::root_keys().collect();
        let position = keys.iter().position(|key| *key == s.push_to_talk_key);
        let selected = if client::voice::ptt::known(&s.push_to_talk_key) { s.push_to_talk_key.as_str() } else { t!("Unavailable") };
        let change = panel.row(bp, ui, voice_id((session, "ptt-key")), t!("Push-to-talk key"),
            Some(t!("Select next key")), Some(selected), false, enabled && !keys.is_empty());
        if change && !keys.is_empty() {
            let next_index = position.map_or(0, |i| (i + 1) % keys.len());
            if position != Some(next_index) {
                let mut next = s.clone(); next.push_to_talk_key = keys[next_index].to_string();
                controls.choose(Intent::Settings(next));
            }
        }
        if s.push_to_talk {
            panel.text(ui, t!("Hold the chosen key to talk after allowing the microphone."), false);
        }
    }
}

pub(super) fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, friend: Option<SteamId>) -> f32 {
    show_voice(bp, ui, f, top, View::Friend(friend))
}

pub(super) fn show_voice(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, view: View) -> f32 {
    let mut panel = Panel::new(bp, ui, f, top);
    let mut controls = Controls::new(bp, ui, f, view);
    let state = &f.app.state;
    panel.text(ui, match view { View::Friend(_) => t!("Voice chat"), View::Group(_) => t!("Voice channels") }, true);
    if session_scope(state).is_none() || f.app.demo {
        panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        controls.finish(ui, f);
        return (panel.y - top).max(f.view.height());
    }
    // Never echo backend free-form errors; they may contain private details.
    let feedback = voice_id("room-join-rejected");
    let local_rejected = controls.session.is_some_and(|session|
        ui.ctx().data(|d| d.get_temp::<(View, VoiceSessionScope, u64)>(feedback))
            == Some((view, session, controls.visit)));
    if !local_rejected {
        ui.ctx().data_mut(|d| d.remove::<(View, VoiceSessionScope, u64)>(feedback));
    }
    if state.voice_problem.is_some() || local_rejected {
        panel.text(ui, t!("Voice request rejected. Check the current session and retry."), false);
    }
    if let Some(ended) = state.voice_ended.as_ref() {
        panel.text(ui, match ended {
            CallEnd::Finished => t!("Voice chat ended"),
            CallEnd::Declined => t!("Voice call declined"),
            CallEnd::NoAnswer => t!("No answer"),
            CallEnd::Failed(_) => t!("Voice chat failed. Try again."),
        }, false);
    }
    if controls.pending.is_some() {
        controls.confirmation(&mut panel, bp, ui, f);
        controls.finish(ui, f);
        return (panel.y - top).max(f.view.height());
    }

    if let Some(call) = state.voice.call.as_ref().filter(|call| view.includes(call.target)) {
        render_call(bp, ui, f, &mut panel, &mut controls, call);
    } else if state.voice.call.is_some() {
        panel.text(ui, t!("Already in another voice chat"), false);
    }
    match view {
        View::Friend(friend) => {
            let mut incoming = std::collections::HashSet::new();
            for &id in &state.voice.incoming {
                if !view.includes(CallTarget::Friend(id)) || !is_friend(state, id) || !incoming.insert(id) { continue; }
                panel.text(ui, &state.persona(id).display_name(), true);
                panel.text(ui, t!("Calling you…"), false);
                let answer_id = voice_id((controls.session, id, "accept"));
                if panel.row(bp, ui, answer_id, t!("Answer"), None, None, false, state.voice.call.is_none()) {
                    controls.activate(bp, answer_id, Confirm::Accept(id));
                }
                if panel.row(bp, ui, voice_id((controls.session, id, "decline")), t!("Decline"),
                    None, None, true, true) {
                    controls.choose(Intent::Decline(id));
                }
            }
            if state.voice.call.is_none() {
                let mut friends: Vec<_> = state.friends.keys().copied().filter(|id| is_friend(state, *id)
                    && friend.is_none_or(|chosen| chosen == *id) && !incoming.contains(id)).collect();
                friends.sort_unstable();
                if friends.is_empty() && incoming.is_empty() { panel.text(ui, t!("No friends available for voice"), false); }
                for id in friends {
                    let name = state.persona(id).display_name();
                    let key = voice_id((controls.session, id, "call"));
                    if panel.row(bp, ui, key, &name, None, Some(t!("Start a voice call")), false, true) {
                        controls.activate(bp, key, Confirm::Start(CallTarget::Friend(id)));
                    }
                }
            }
        }
        View::Group(group) => {
            let rooms = super::group_voice::rooms(state, group);
            if rooms.is_empty() { panel.text(ui, t!("No voice channels available"), false); }
            for room in rooms {
                let ticket = controls.session.and_then(|session|
                    f.app.client.voice_room_ticket(session, group, room.id))
                    .filter(|ticket| current_room_ticket(state, &f.app.client, *ticket));
                let key = voice_id((controls.session, group, room.id, ticket, "room"));
                let members = t!("{n} people in voice", n = room.members);
                let target = CallTarget::Room { group, room: room.id };
                if state.voice.call.as_ref().is_some_and(|call| call.target == target) { continue; }
                if panel.row(bp, ui, key, &room.name, Some(&members), Some(t!("Join voice")), false,
                    state.voice.call.is_none() && ticket.is_some()) {
                    if let Some(ticket) = ticket {
                        controls.activate(bp, key, Confirm::JoinRoom(ticket));
                    }
                }
                if ticket.is_none() {
                    panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
                }
            }
        }
    }
    settings(bp, ui, f, &mut panel, &mut controls);
    controls.finish(ui, f);
    (panel.y - top + 24.0 * panel.scale).max(f.view.height())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope(account: u64, epoch: u64, generation: u64) -> VoiceCallScope {
        VoiceCallScope { session: VoiceSessionScope { account, epoch }, generation, target: CallTarget::Friend(9) }
    }
    #[test]
    fn ui_w08_voice_confirmation_rejects_switch_and_reconnect() {
        let original = scope(7, 1, 1);
        let pending = Pending { view: View::Friend(Some(9)), session: original.session,
            action: Confirm::Microphone(original), visit: 5, armed_frame: 10, seen_frame: 10, origin: Id::NULL };
        assert!(pending.valid(View::Friend(Some(9)), Some(original.session), 5, 11));
        assert!(!pending.accept(10));
        assert!(pending.accept(11));
        assert!(!pending.valid(View::Friend(Some(9)), Some(scope(7, 2, 1).session), 5, 11));
        assert!(!pending.valid(View::Friend(Some(9)), Some(scope(8, 1, 1).session), 5, 11));
        assert!(!pending.valid(View::Friend(Some(9)), None, 5, 11));
        assert!(!pending.valid(View::Group(9), Some(original.session), 5, 11));
        assert!(!pending.valid(View::Friend(Some(9)), Some(original.session), 6, 11));
        assert!(!pending.valid(View::Friend(Some(9)), Some(original.session), 5, 12));
    }
    #[test]
    fn ui_w13_voice_room_confirmation_does_not_refresh_lease_or_follow_focus() {
        let session = VoiceSessionScope { account: 7, epoch: 1 };
        let ticket = VoiceRoomTicket { session, group: 9, room: 8, lease: 10 };
        let pending = Pending { view: View::Group(9), session, action: Confirm::JoinRoom(ticket),
            visit: 4, armed_frame: 10, seen_frame: 10, origin: Id::NULL };
        let fresh = VoiceRoomTicket { lease: 11, ..ticket };
        assert!(pending.valid(View::Group(9), Some(session), 4, 11));
        assert!(!pending.accept(10));
        assert!(pending.accept(11));
        assert!(!pending.valid(View::Group(9), None, 4, 11));
        assert!(!pending.valid(View::Group(9), Some(session), 5, 11));
        assert!(!pending.valid(View::Group(9), Some(VoiceSessionScope { epoch: 2, ..session }), 4, 11));
        assert_ne!(pending.action, Confirm::JoinRoom(fresh));
        assert!(!ticket.identifies(VoiceSessionScope { epoch: 2, ..session }));
        assert!(!(VoiceRoomTicket { lease: 0, ..ticket }).identifies(session));

        let mut state = State { link: client::Link::Online, steam_id: session.account,
            voice_session_scope: Some(session), ..Default::default() };
        state.chat_groups.insert(9, model::ChatGroup { id: 9,
            rooms: vec![model::ChatRoomChannel { id: 8, voice_allowed: true, ..Default::default() }],
            ..Default::default() });
        let intent = || Intent::Confirmed(Confirm::JoinRoom(ticket));
        assert!(confirm_allowed(&state, pending.action, |shown| shown == ticket));
        assert!(!confirm_allowed(&state, pending.action, |shown| shown == fresh));
        assert!(matches!(route(&state, session, intent(), |shown| shown == ticket),
            Some(Command::VoiceRoomJoinScoped(sent)) if sent == ticket));
        assert!(route(&state, session, intent(), |shown| shown == fresh).is_none());
        assert!(route(&state, session, Intent::Confirmed(Confirm::Start(ticket.target())),
            |_| true).is_none());
        state.chat_groups.get_mut(&9).unwrap().rooms.push(model::ChatRoomChannel {
            id: 8, voice_allowed: false, ..Default::default()
        });
        assert!(route(&state, session, intent(), |_| true).is_none());
    }
    #[test]
    fn ui_w08_voice_microphone_requires_exact_current_connected_generation() {
        let original = scope(7, 1, 1);
        assert!(may_grant(original.session, Some(original.session), original, Some(original), CallPhase::InCall, true));
        assert!(!may_grant(original.session, Some(original.session), original, Some(scope(7, 1, 2)), CallPhase::InCall, true));
        assert!(!may_grant(original.session, Some(scope(7, 2, 1).session), original, Some(original), CallPhase::InCall, true));
        assert!(!may_grant(original.session, Some(original.session), original, Some(original), CallPhase::Ringing, true));
        assert!(!may_grant(original.session, Some(original.session), original, Some(original), CallPhase::InCall, false));
    }
    #[test]
    fn ui_w08_voice_offline_or_unbound_session_dispatches_nothing() {
        let state = State::default();
        let original = scope(7, 1, 1);
        for intent in [
            Intent::Confirmed(Confirm::Start(CallTarget::Friend(9))),
            Intent::Confirmed(Confirm::Accept(9)), Intent::Decline(9),
            Intent::Confirmed(Confirm::Microphone(original)),
            Intent::Scoped(original, VoiceOp::SetMuted(false)),
            Intent::Scoped(original, VoiceOp::SetMuted(true)),
            Intent::Scoped(original, VoiceOp::Leave),
            Intent::Devices, Intent::Settings(VoiceSettings::default()),
        ] {
            assert!(route(&state, original.session, intent, |_| false).is_none());
        }
    }
    #[test]
    fn ui_w08_voice_settings_cannot_smuggle_participant_gain_or_invent_devices() {
        let state = State::default();
        let mut next = state.voice_settings.clone();
        assert!(!settings_allowed(&state, &next));
        next.set_volume(71, 0.0);
        assert!(!settings_allowed(&state, &next));
        let mut next = state.voice_settings.clone();
        next.input = Some("departed-device".into());
        assert!(!settings_allowed(&state, &next));
        let mut next = state.voice_settings.clone();
        next.input_volume = f32::NAN;
        assert!(!settings_allowed(&state, &next));
    }
    #[test]
    fn ui_w08_voice_no_fabricated_devices_and_bounded_volume() {
        let list = devices(&[
            AudioDevice { id: "same".into(), name: "First".into() },
            AudioDevice { id: "same".into(), name: "Duplicate".into() },
            AudioDevice { id: "different".into(), name: "First".into() },
        ]);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].0, None);
        assert_eq!(list[1].0.as_deref(), Some("same"));
        assert_eq!(list[2].0.as_deref(), Some("different"));
        assert_eq!(step_volume(4.0, 1.0), 4.0);
        assert_eq!(step_volume(0.0, -1.0), 0.0);
        assert_eq!(sane_volume(f32::NAN), 1.0);
    }
}
