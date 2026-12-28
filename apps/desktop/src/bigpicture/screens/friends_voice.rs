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
    VoiceRoomTicket, VoiceSessionScope, VoiceSettingsChange, VoiceSettingsOutcome, VoiceSettingsTicket};
use client::{Command, State};
use ui::widgets as w;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_SETTINGS_REQUEST: AtomicU64 = AtomicU64::new(0);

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
    Microphone(VoiceCallScope, u64),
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
    Settings(VoiceSettingsChange),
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
        Intent::Confirmed(Confirm::Microphone(scope, capture_revision)) => {
            let call = state.voice.call.as_ref()?;
            if !may_grant(expected, Some(session), scope, call_scope(state), call.phase, call.muted)
                || !target_allowed(state, scope.target)
                || state.voice_settings.readback.capture != Some((scope, capture_revision)) { return None; }
            // Only the ticket observed before showing the confirmation may grant.
            Command::VoiceScoped(scope, VoiceOp::GrantMicrophone { capture_revision })
        }
        Intent::Scoped(scope, op) => {
            if !fresh_snapshot(expected, Some(session), scope, call_scope(state)) { return None; }
            let call = state.voice.call.as_ref()?;
            let valid = match &op {
                VoiceOp::Leave | VoiceOp::SetMuted(true) => true,
                VoiceOp::SetDeaf(_) => call.phase == CallPhase::InCall,
                _ => false,
            };
            if !valid { return None; }
            Command::VoiceScoped(scope, op)
        }
        Intent::Settings(change) if settings_allowed(state, &change) => {
            let request = NEXT_SETTINGS_REQUEST.fetch_update(Ordering::AcqRel, Ordering::Acquire, |id|
                id.checked_add(1)).ok()? + 1;
            Command::VoiceSessionScoped(session, VoiceOp::ChangeSettings { ticket: VoiceSettingsTicket {
                session, call: call_scope(state), revision: state.voice_settings.readback.revision, request,
            }, change })
        }
        Intent::Devices => Command::VoiceSessionScoped(session, VoiceOp::ListDevices),
        _ => return None,
    };
    Some(out)
}

fn settings_allowed(state: &State, change: &VoiceSettingsChange) -> bool {
    use VoiceSettingsChange::*;
    let Some(session) = session_scope(state) else { return false; };
    let old = &state.voice_settings;
    let call = state.voice.call.as_ref();
    if old.readback.session != Some(session) || (call.is_some() && call_scope(state).is_none()) {
        return false;
    }
    let member = |id: SteamId, revision: u64| id != 0 && id != state.steam_id && revision != 0
        && call.is_some_and(|c| c.phase == CallPhase::InCall && c.people.iter()
            .filter(|p| p.steam_id == id && p.stream_revision == revision).count() == 1);
    let gain_valid = |gain: f32| gain.is_finite() && (0.0..=4.0).contains(&gain);
    match change {
        Input(selected) | Output(selected) => {
            let input = matches!(change, Input(_));
            let current = if input { &old.input } else { &old.output };
            selected != current && call.is_none_or(|c| c.phase == CallPhase::InCall)
                && state.voice_devices.as_ref().is_some_and(|(ins, outs)| {
                    let list = if input { ins } else { outs };
                    selected.as_ref().map_or_else(|| !list.is_empty(), |id|
                        list.iter().filter(|device| &device.id == id).count() == 1)
                })
        }
        InputGain(gain) => gain_valid(*gain) && old.input_volume != *gain,
        OutputGain(gain) => gain_valid(*gain) && old.output_volume != *gain,
        PushToTalk(on) => *on != old.push_to_talk
            && (!*on || client::voice::ptt::known(&old.push_to_talk_key)),
        PushToTalkKey(key) => *key != old.push_to_talk_key && client::voice::ptt::known(key),
        PersonGain { who, stream_revision, gain } =>
            member(*who, *stream_revision) && gain_valid(*gain) && old.volume_of(*who) != *gain,
        PersonMute { who, stream_revision, muted } =>
            member(*who, *stream_revision) && old.muted_for_me(*who) != *muted,
    }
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

    fn review_description(&mut self, ui: &Ui, label: &str) -> bool {
        let galley = ui.painter().layout(label.to_owned(), w::font_medium(17.0 * self.scale),
            SpPalette::GREYNEUTRAL_11, self.width);
        let pos = pos2(self.left, self.y + 7.0 * self.scale);
        let bounds = Rect::from_min_size(pos, galley.size());
        let visible = bounds.is_positive() && ui.clip_rect().contains_rect(bounds);
        self.y += bounds.height() + 22.0 * self.scale;
        ui.painter().galley(pos, galley, SpPalette::GREYNEUTRAL_11);
        visible
    }

    /// Pointer uses the actual full rail; controller gets independent focusable
    /// decrement/increment targets. Paint/drag previews don't commit an edit.
    fn gain_slider(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, value: f32, enabled: bool) -> Option<f32> {
        let s = self.scale;
        let h = (52.0 * s).max(paint::MIN_HIT_TARGET_PX);
        let r = Rect::from_min_size(pos2(self.left, self.y), vec2(self.width, h));
        self.y += h + 5.0 * s;
        let edge = (58.0 * s).min(r.width() * 0.18);
        let minus = Rect::from_min_max(r.min, pos2(r.left() + edge, r.bottom()));
        let plus = Rect::from_min_max(pos2(r.right() - edge, r.top()), r.max);
        let rail = Rect::from_min_max(pos2(minus.right() + 8.0 * s, r.top()),
            pos2(plus.left() - 8.0 * s, r.bottom()));
        let visible = ui.clip_rect().intersect(rail);
        let track = rail.shrink2(vec2(10.0 * s, 0.0));
        let response = (enabled && visible.is_positive() && track.width() > 1.0)
            .then(|| ui.interact(visible, id.with("track"), egui::Sense::click_and_drag()));
        let candidate = response.as_ref().and_then(|hit| hit.interact_pointer_pos())
            .filter(|p| visible.contains(*p)).map(|p|
                (((p.x - track.left()) / track.width()).clamp(0.0, 1.0) * 400.0).round() / 100.0);
        let y = rail.center().y + 6.0 * s;
        let p = ui.painter_at(r);
        p.rect_filled(r, 0.0, SpPalette::GREYNEUTRAL_5);
        if track.width() > 1.0 {
            let shown = response.as_ref().filter(|hit| hit.dragged()).and(candidate).unwrap_or(value);
            let x = egui::lerp(track.left()..=track.right(), shown / 4.0);
            p.line_segment([pos2(track.left(), y), pos2(track.right(), y)], egui::Stroke::new(4.0 * s, SpPalette::GREYNEUTRAL_10));
            p.line_segment([pos2(track.left(), y), pos2(x, y)], egui::Stroke::new(4.0 * s, SpPalette::BLUE_8));
            p.circle_filled(pos2(x, y), 5.0 * s, SpPalette::HIGH_EMPHASIS);
            paint::line(&p, pos2(rail.left(), rail.top() + 6.0 * s), egui::Align2::LEFT_TOP,
                &format!("{:.0}%", shown * 100.0), w::font_medium(14.0 * s),
                SpPalette::HIGH_EMPHASIS, rail.width());
        }
        if !enabled { return None; }
        let down = sp_row_action(ui, &mut bp.focus, id.with("down"), minus, ui.clip_rect(),
            "−", None, None, false, s).activated;
        let up = sp_row_action(ui, &mut bp.focus, id.with("up"), plus, ui.clip_rect(),
            "+", None, None, false, s).activated;
        let chosen = if down { Some(step_volume(value, -1.0)) } else if up { Some(step_volume(value, 1.0)) }
            else if response.as_ref().is_some_and(|r| r.clicked() || r.drag_stopped()) { candidate }
            else { None };
        chosen.filter(|gain| *gain != value && ui.input(|i| i.raw.focused))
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
                SpPalette::GREYNEUTRAL_10, (rect.width() * 0.54).max(1.0));
            if let Some(value) = value {
                paint::line(ui.painter(), rect.right_center() - vec2(14.0 * self.scale, 0.0),
                    egui::Align2::RIGHT_CENTER, value, w::font_medium(14.0 * self.scale),
                    SpPalette::GREYNEUTRAL_10, (rect.width() * 0.40).max(1.0));
            }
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
        Confirm::Microphone(scope, revision) => state.voice.call.as_ref().is_some_and(|c|
            call_scope(state) == Some(scope) && target_allowed(state, scope.target)
                && state.voice_settings.readback.capture == Some((scope, revision))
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

/// Same one-shot cancellation used by touch and the host's physical B route.
/// Focus is restored only to the currently armed visit's origin.
pub(crate) fn cancel_pending(bp: &mut BigPicture, ctx: &egui::Context,
    owner: VoiceSessionScope, visit: u64) -> bool {
    let key = voice_id("confirmation");
    let frame = ctx.cumulative_frame_nr();
    let pending = ctx.data_mut(|d| {
        let p = d.get_temp::<Pending>(key)?;
        if !p.valid(p.view, Some(owner), visit, frame) { return None; }
        d.remove::<Pending>(key);
        Some(p)
    });
    let Some(p) = pending else { return false; };
    bp.preferred = Some(p.origin);
    bp.focus.current = bp.preferred;
    true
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
            Confirm::Microphone(..) => {
                panel.text(ui, t!("Microphone permission"), true);
                t!("Allow others in this call to hear your microphone?")
            }
        };
        let review_visible = panel.review_description(ui, description);
        let cancel = panel.row(bp, ui, voice_id("confirm-cancel"), t!("Cancel"), None, None, false, true);
        let label = match p.action {
            Confirm::Start(_) | Confirm::JoinRoom(_) => t!("Confirm and start listening"),
            Confirm::Accept(_) => t!("Confirm and answer"),
            Confirm::Microphone(..) => t!("Allow microphone for this call"),
        };
        if cancel {
            cancel_pending(bp, ui.ctx(), p.session, p.visit);
            self.pending = None;
        } else if panel.row(bp, ui, voice_id("confirm-apply"), label, None, None, false, review_visible)
            && review_visible && p.accept(self.frame) {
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
                        Command::VoiceScoped(_, VoiceOp::Leave | VoiceOp::SetMuted(_) | VoiceOp::GrantMicrophone { .. })
                        | Command::VoiceSessionScoped(_, VoiceOp::CallFriend(_) | VoiceOp::Accept(_))
                        | Command::VoiceRoomJoinScoped(_) => true,
                        Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings { change:
                            VoiceSettingsChange::PushToTalk(_) | VoiceSettingsChange::PushToTalkKey(_)
                            | VoiceSettingsChange::Input(_), .. }) => true,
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
                        other => {
                            if let Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings { ticket, .. }) = &other {
                                ui.ctx().data_mut(|d| d.insert_temp(voice_id("settings-request"),
                                    (self.view, self.visit, *ticket)));
                            }
                            f.app.client.send(other);
                        }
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
        CallPhase::Reconnecting => t!("Reconnecting audio…"),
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
        let revision = state.voice_settings.readback.capture.filter(|(c, _)| *c == scope).map(|(_, r)| r);
        if panel.row(bp, ui, mic_id, t!("Microphone off"), None, Some(t!("Allow microphone")),
            false, enabled && target_allowed(state, call.target) && revision.is_some())
            && let Some(revision) = revision {
            controls.activate(bp, mic_id, Confirm::Microphone(scope, revision));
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
        let stream_revision = person.stream_revision;
        let ready = enabled && stream_revision != 0 && state.voice_settings.readback.session == Some(scope.session);
        let key = voice_id((scope, controls.visit, id, stream_revision));
        let volume = sane_volume(state.voice_settings.volume_of(id));
        if let Some(gain) = panel.gain_slider(bp, ui, key.with("volume"), volume, ready) {
            controls.choose(Intent::Settings(VoiceSettingsChange::PersonGain { who: id, stream_revision, gain }));
        }
        let muted = state.voice_settings.muted_for_me(id);
        if panel.row(bp, ui, key.with("mute"), if muted { t!("Unmute for me") } else { t!("Mute for me") },
            None, Some(if muted { t!("Muted") } else { t!("On") }), false, ready) {
            controls.choose(Intent::Settings(VoiceSettingsChange::PersonMute { who: id, stream_revision, muted: !muted }));
        }
        if stream_revision == 0 { panel.text(ui, t!("Waiting for this participant’s audio stream."), false); }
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
    let mut counts = std::collections::HashMap::new();
    for entry in entries { *counts.entry(&entry.id).or_insert(0usize) += 1; }
    for entry in entries {
        if !entry.id.is_empty() && counts.get(&entry.id) == Some(&1) {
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
    let current = selected_index.map_or(t!("Current selection unavailable"), |i| options[i].1.as_str());
    let next = selected_index.map_or(0, |i| (i + 1) % options.len());
    let change = panel.row(bp, ui, voice_id((scope, key)), label, Some(t!("Select next device")),
        Some(current), false, enabled && !list.is_empty()
            && (options.len() > 1 || selected_index.is_none()));
    (change && selected_index != Some(next)).then(|| options[next].0.clone())
}

fn settings(bp: &mut BigPicture, ui: &Ui, f: &Frame, panel: &mut Panel, controls: &mut Controls) {
    let Some(session) = controls.session else { return };
    let enabled = controls.pending.is_none() && controls.intent.is_none();
    let state = &f.app.state;
    let s = &state.voice_settings;
    let scope_ready = s.readback.session == Some(session);
    panel.text(ui, t!("Voice settings"), true);
    let observed = ui.ctx().data(|d| d.get_temp::<(View, u64, VoiceSettingsTicket)>(voice_id("settings-request")));
    if let Some((_, _, ticket)) = observed.filter(|(view, visit, ticket)|
        *view == controls.view && *visit == controls.visit && ticket.session == session && ticket.call == call_scope(state))
        && let Some(receipt) = s.readback.receipt.as_ref().filter(|r| r.ticket == ticket)
    {
        match receipt.outcome {
            VoiceSettingsOutcome::Unavailable => panel.text(ui, t!("Device or stream unavailable. Kept the previous setting."), false),
            VoiceSettingsOutcome::Stale => panel.text(ui, t!("Voice settings changed. Review and try again."), false),
            VoiceSettingsOutcome::Invalid => panel.text(ui, t!("This voice setting is unavailable."), false),
            VoiceSettingsOutcome::Preference => panel.text(ui, t!("Selected for the next voice connection."), false),
            VoiceSettingsOutcome::Applied => {}
        }
    }
    if panel.row(bp, ui, voice_id((session, "devices")), t!("Look for devices again"), None, None, false, enabled) {
        controls.choose(Intent::Devices);
    }
    if let Some((inputs, outputs)) = state.voice_devices.as_ref() {
        // Revoke first before changing input. Device preference itself grants nothing.
        let live = state.voice.call.as_ref().is_none_or(|call| call.phase == CallPhase::InCall);
        if inputs.is_empty() { panel.text(ui, t!("No microphone devices found"), false); }
        if outputs.is_empty() { panel.text(ui, t!("No output devices found"), false); }
        if let Some(value) = settings_row(bp, ui, panel, session, "input", &s.input, inputs, enabled && live && scope_ready) {
            controls.choose(Intent::Settings(VoiceSettingsChange::Input(value)));
        }
        if state.voice.call.as_ref().is_some_and(|c| !c.muted) {
            panel.text(ui, t!("Changing microphones revokes microphone permission for this call."), false);
        }
        if let Some(value) = settings_row(bp, ui, panel, session, "output", &s.output, outputs, enabled && live && scope_ready) {
            controls.choose(Intent::Settings(VoiceSettingsChange::Output(value)));
        }
    } else {
        panel.text(ui, t!("Device list unavailable. Select refresh to retry."), false);
        for (key, label, selected) in [("input", t!("Microphone"), &s.input),
            ("output", t!("Speakers or headphones"), &s.output)] {
            panel.row(bp, ui, voice_id((session, key)), label, None,
                Some(if selected.is_some() { t!("Current selection unavailable") } else { t!("System default") }),
                false, false);
        }
    }
    for (key, label, volume) in [
        ("input-vol", t!("Microphone volume"), s.input_volume),
        ("output-vol", t!("Voice volume"), s.output_volume),
    ] {
        let volume = sane_volume(volume);
        let shown = format!("{:.0}%", volume * 100.0);
        for (direction, step) in [(t!("Lower volume"), -1.0), (t!("Raise volume"), 1.0)] {
            if panel.row(bp, ui, voice_id((session, key, step > 0.0)), label, Some(direction),
                Some(&shown), false, enabled && scope_ready && if step > 0.0 { volume < 4.0 } else { volume > 0.0 }) {
                let gain = step_volume(volume, step);
                controls.choose(Intent::Settings(if key == "input-vol" { VoiceSettingsChange::InputGain(gain) }
                    else { VoiceSettingsChange::OutputGain(gain) }));
            }
        }
    }
    if panel.row(bp, ui, voice_id((session, "ptt")), t!("Push to talk"), None,
        Some(if s.push_to_talk { t!("On") } else { t!("Off") }), false,
        enabled && scope_ready && (s.push_to_talk || client::voice::ptt::known(&s.push_to_talk_key))) {
        controls.choose(Intent::Settings(VoiceSettingsChange::PushToTalk(!s.push_to_talk)));
    }
    // Bounded choices only; no device enumeration, global monitor or side
    // effect on entry. Changing the preference is not microphone consent.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    for &key in client::voice::ptt::PAD_KEYS {
        let selected = s.push_to_talk_key == key;
        if panel.row(bp, ui, voice_id((session,"pad-ptt",key)), t!("Push-to-talk key"),
            Some(key), selected.then_some(t!("Selected")), false, enabled && scope_ready && !selected) {
            controls.choose(Intent::Settings(VoiceSettingsChange::PushToTalkKey(key.into())));
        }
    }
    {
        let keys: Vec<&str> = client::voice::ptt::root_keys().collect();
        let position = keys.iter().position(|key| *key == s.push_to_talk_key);
        let selected = if client::voice::ptt::known(&s.push_to_talk_key) { s.push_to_talk_key.as_str() } else { t!("Unavailable") };
        let change = panel.row(bp, ui, voice_id((session, "ptt-key")), t!("Push-to-talk key"),
            Some(t!("Select next key")), Some(selected), false, enabled && scope_ready && !keys.is_empty());
        if change && !keys.is_empty() {
            let next_index = position.map_or(0, |i| (i + 1) % keys.len());
            if position != Some(next_index) {
                controls.choose(Intent::Settings(VoiceSettingsChange::PushToTalkKey(keys[next_index].to_string())));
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
            action: Confirm::Microphone(original, 1), visit: 5, armed_frame: 10, seen_frame: 10, origin: Id::NULL };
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

        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = session.account;
        state.voice_session_scope = Some(session);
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
        assert!(!may_grant(original.session, Some(original.session), original, Some(original), CallPhase::Reconnecting, true));
        assert!(!may_grant(original.session, Some(original.session), original, Some(original), CallPhase::InCall, false));
    }
    #[test]
    fn ui_w15_microphone_dialog_cannot_survive_same_call_media_revision() {
        let scope = scope(7, 4, 2);
        let session = scope.session;
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(session);
        state.voice_call_scope = Some(scope);
        state.friends.insert(9, Relationship::Friend);
        state.voice.call = Some(Call { target: scope.target, phase: CallPhase::InCall, people: Vec::new(),
            muted: true, deaf: false, mic_problem: None, speaker_problem: None });
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.capture = Some((scope, 8));
        let old = Confirm::Microphone(scope, 7);
        let fresh = Confirm::Microphone(scope, 8);
        assert!(!confirm_allowed(&state, old, |_| false));
        assert!(route(&state, session, Intent::Confirmed(old), |_| false).is_none());
        assert!(matches!(route(&state, session, Intent::Confirmed(fresh), |_| false),
            Some(Command::VoiceScoped(_, VoiceOp::GrantMicrophone { capture_revision: 8 }))));
    }

    #[test]
    fn ui_w08_voice_offline_or_unbound_session_dispatches_nothing() {
        let state = State::default();
        let original = scope(7, 1, 1);
        for intent in [
            Intent::Confirmed(Confirm::Start(CallTarget::Friend(9))),
            Intent::Confirmed(Confirm::Accept(9)), Intent::Decline(9),
            Intent::Confirmed(Confirm::Microphone(original, 1)),
            Intent::Scoped(original, VoiceOp::SetMuted(false)),
            Intent::Scoped(original, VoiceOp::SetMuted(true)),
            Intent::Scoped(original, VoiceOp::Leave),
            Intent::Devices, Intent::Settings(VoiceSettingsChange::InputGain(0.5)),
        ] {
            assert!(route(&state, original.session, intent, |_| false).is_none());
        }
    }
    #[test]
    fn ui_w15_voice_settings_refuse_unbound_member_devices_and_nan() {
        let session = scope(7, 3, 1).session;
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(session);
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.revision = 4;
        let gain = VoiceSettingsChange::InputGain(0.5);
        assert!(settings_allowed(&state, &gain));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::InputGain(f32::NAN)));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::PersonGain { who: 71, stream_revision: 7, gain: 0.0 }));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::Input(Some("departed-device".into()))));
        assert!(matches!(route(&state, session, Intent::Settings(gain), |_| false),
            Some(Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings { ticket, .. }))
                if ticket.session == session && ticket.call.is_none() && ticket.revision == 4 && ticket.request != 0));
    }
    #[test]
    fn ui_w08_voice_no_fabricated_devices_and_bounded_volume() {
        let list = devices(&[
            AudioDevice { id: "same".into(), name: "First".into() },
            AudioDevice { id: "same".into(), name: "Duplicate".into() },
            AudioDevice { id: "different".into(), name: "First".into() },
        ]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].0, None);
        assert_eq!(list[1].0.as_deref(), Some("different"));
        assert_eq!(step_volume(4.0, 1.0), 4.0);
        assert_eq!(step_volume(0.0, -1.0), 0.0);
        assert_eq!(sane_volume(f32::NAN), 1.0);
    }
}
