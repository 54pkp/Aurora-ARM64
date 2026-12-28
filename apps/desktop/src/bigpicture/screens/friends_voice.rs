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
use crate::bigpicture::focus::Place;
use crate::bigpicture::paint;
use i18n::t;
use model::{Relationship, SteamId};
use model::voice::{AudioDevice, Call, CallEnd, CallPhase, CallTarget, VoiceCallScope, VoiceInviteTicket, VoiceOp,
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
    Accept(VoiceInviteTicket),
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
    Decline(VoiceInviteTicket),
    Scoped(VoiceCallScope, VoiceOp),
    Settings(VoiceSettingsChange),
    Device { input: bool, selected: Option<String>, inventory: u64, call: Option<VoiceCallScope> },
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

fn current_invite(state: &State, ticket: VoiceInviteTicket) -> bool {
    session_scope(state).is_some_and(|scope| ticket.identifies(scope))
        && is_friend(state, ticket.peer) && state.voice.incoming_tickets.contains(&ticket)
}

fn can_start(state: &State, target: CallTarget) -> bool {
    state.voice.call.is_none() && target_allowed(state, target)
        && !matches!(target, CallTarget::Friend(id) if state.voice.incoming.contains(&id)
            || state.voice.incoming_tickets.iter().any(|ticket| ticket.peer == id))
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
    let intent = match intent {
        Intent::Device { input, selected, inventory, call } => {
            if state.voice_settings.readback.inventory_revision != Some(inventory)
                || call_scope(state) != call {
                return None;
            }
            Intent::Settings(if input { VoiceSettingsChange::Input(selected) }
                else { VoiceSettingsChange::Output(selected) })
        }
        other => other,
    };
    let out = match intent {
        Intent::Confirmed(Confirm::Start(CallTarget::Friend(id)))
            if can_start(state, CallTarget::Friend(id)) =>
            Command::VoiceSessionScoped(session, VoiceOp::CallFriend(id)),
        Intent::Confirmed(Confirm::JoinRoom(ticket)) if ticket.identifies(session)
            && can_start(state, ticket.target()) && live_room(ticket) =>
            Command::VoiceRoomJoinScoped(ticket),
        Intent::Confirmed(Confirm::Accept(ticket)) if state.voice.call.is_none()
            && current_invite(state, ticket) =>
            Command::VoiceSessionScoped(session, VoiceOp::Accept(ticket)),
        Intent::Decline(ticket) if current_invite(state, ticket) =>
            Command::VoiceSessionScoped(session, VoiceOp::Decline(ticket)),
        Intent::Confirmed(Confirm::Microphone(scope, capture_revision)) => {
            let call = state.voice.call.as_ref()?;
            if !client::voice::ptt_config_valid(&state.voice_settings)
                || !may_grant(expected, Some(session), scope, call_scope(state), call.phase, call.muted)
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
            // Selecting the saved preference is an explicit reopen, not a
            // no-op. Never target a stale inventory or queue two same-direction opens.
            old.readback.inventory_revision.is_some()
                && old.readback.device(input).pending.as_ref().is_none_or(|(ticket, _)|
                    ticket.session != session || ticket.call != call_scope(state))
                && call.is_none_or(|c| c.phase == CallPhase::InCall)
                && state.voice_devices.as_ref().is_some_and(|(ins, outs)| {
                    let list = if input { ins } else { outs };
                    selected.as_ref().map_or_else(|| !list.is_empty(), |id|
                        list.iter().filter(|device| &device.id == id).count() == 1)
                })
        }
        InputGain(gain) => gain_valid(*gain) && old.input_volume != *gain,
        OutputGain(gain) => gain_valid(*gain) && old.output_volume != *gain,
        PushToTalk(on) => *on != old.push_to_talk && client::voice::ptt_edit_valid(old, change),
        PushToTalkKey(key) => *key != old.push_to_talk_key && client::voice::ptt_edit_valid(old, change),
        PersonGain { who, stream_revision, gain } =>
            member(*who, *stream_revision) && gain_valid(*gain) && old.volume_of(*who) != *gain,
        PersonMute { who, stream_revision, muted } =>
            member(*who, *stream_revision) && old.muted_for_me(*who) != *muted,
    }
}

fn voice_id(key: impl std::hash::Hash + std::fmt::Debug) -> Id { Id::unique(("bp-voice", key)) }

fn next_root_ptt_key(current: &str) -> Option<&'static str> {
    let mut first = None;
    let mut after_current = false;
    for key in client::voice::ptt::root_keys().filter(|key| client::voice::native_ptt_key_assignable(key)) {
        first.get_or_insert(key);
        if after_current {
            return Some(key);
        }
        after_current = key == current;
    }
    first.filter(|key| *key != current)
}

struct Panel {
    left: f32,
    width: f32,
    y: f32,
    scale: f32,
    input_blocked: bool,
}

impl Panel {
    fn new(bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32) -> Self {
        let scale = steam_views_scale(bp, ui, f);
        let pad = f.pad.min(f.view.width() * 0.08);
        Self { left: f.view.left() + pad, width: (f.view.width() - 2.0 * pad).max(1.0),
            y: top + 12.0 * scale, scale, input_blocked: false }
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
        let response = (enabled && !self.input_blocked && visible.is_positive() && track.width() > 1.0)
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
        if !enabled || self.input_blocked { return None; }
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
        if enabled && ui.is_enabled() && !self.input_blocked {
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

type InvitePresentation = (View, u64, u64, Vec<VoiceInviteTicket>, Vec<VoiceInviteTicket>);

fn invite_armed_tickets(view: View, visit: u64, frame: u64,
    live: &[VoiceInviteTicket], previous: Option<&InvitePresentation>) -> Vec<VoiceInviteTicket> {
    let prior = previous.filter(|(v, old_visit, _, _, _)| *v == view && *old_visit == visit);
    live.iter().copied().filter(|ticket| prior.is_some_and(|(_, _, old_frame, shown, armed)| {
        if *old_frame == frame { armed.contains(ticket) }
        else { old_frame.saturating_add(1) == frame && shown.contains(ticket) }
    })).collect()
}

fn confirmation_id(action: Confirm, label: &'static str) -> Id {
    match action {
        Confirm::Accept(ticket) => voice_id((ticket, label)),
        _ => voice_id(label),
    }
}

fn confirm_allowed(state: &State, action: Confirm, live_room: impl Fn(VoiceRoomTicket) -> bool) -> bool {
    match action {
        Confirm::Start(target @ CallTarget::Friend(_)) => can_start(state, target),
        Confirm::Start(CallTarget::Room { .. }) => false,
        Confirm::JoinRoom(ticket) => can_start(state, ticket.target()) && live_room(ticket),
        Confirm::Accept(ticket) => state.voice.call.is_none() && current_invite(state, ticket),
        Confirm::Microphone(scope, revision) => client::voice::ptt_config_valid(&state.voice_settings)
            && state.voice.call.as_ref().is_some_and(|c|
                call_scope(state) == Some(scope) && target_allowed(state, scope.target)
                    && state.voice_settings.readback.capture == Some((scope, revision))
                    && c.phase == CallPhase::InCall && c.muted),
    }
}

/// A local picker is bound to one visit, direction, call, and inventory
/// presentation. An old focus/pointer edge cannot apply a new list entry.
#[derive(Clone, Copy)]
struct DevicePicker {
    view: View,
    visit: u64,
    session: VoiceSessionScope,
    call: Option<VoiceCallScope>,
    input: bool,
    inventory: u64,
    origin: Id,
    opened: u64,
    armed: u64,
    seen: u64,
    page: Option<usize>,
}

impl DevicePicker {
    fn same_visit(self, view: View, session: Option<VoiceSessionScope>, visit: u64, frame: u64) -> bool {
        self.view == view && Some(self.session) == session && self.visit == visit
            && (frame == self.seen || frame == self.seen.saturating_add(1))
    }

    fn current(self, state: &State) -> bool {
        session_scope(state) == Some(self.session)
            && state.voice_settings.readback.session == Some(self.session)
            && state.voice_settings.readback.inventory_revision == Some(self.inventory)
            && state.voice_devices.as_ref().is_some_and(|(inputs, outputs)| {
                !(if self.input { inputs } else { outputs }).is_empty()
            })
            && call_scope(state) == self.call
            && state.voice.call.is_some() == self.call.is_some()
            && state.voice.call.as_ref().is_none_or(|call| call.phase == CallPhase::InCall)
    }

    fn can_apply(self, frame: u64, state: &State) -> bool {
        frame > self.armed && frame == self.seen && self.current(state)
    }

    fn id(self, key: impl std::hash::Hash + std::fmt::Debug) -> Id {
        voice_id(("device-choice", self.session, self.view, self.visit, self.call, self.input,
            self.inventory, self.opened, self.page, key))
    }
}

fn return_to_row(bp: &mut BigPicture, origin: Id) {
    bp.preferred = Some(origin);
    bp.focus.current = bp.preferred;
}

// Both dismiss routes keep their original same-frame fences. Do not restore
// focus to a prior visit, but do quarantine its pointer/pad input on retirement.
fn panel_input_fence(ctx: &egui::Context, frame: u64, old_picker: bool,
    retired_picker: bool, expired_invite: bool) -> bool {
    let picker_fence=voice_id("device-picker-dismissed");
    let invite_fence=voice_id("invite-dismissed");
    ctx.data_mut(|d| {
        if retired_picker { d.insert_temp(picker_fence, frame); }
        if expired_invite { d.insert_temp(invite_fence, frame); }
        old_picker || d.get_temp::<u64>(picker_fence)==Some(frame)
            || d.get_temp::<u64>(invite_fence)==Some(frame)
    })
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
    device_picker: Option<DevicePicker>,
    block_panel: bool,
    intent: Option<Intent>,
    enabled: bool,
}

/// Same one-shot cancellation used by touch and the host's physical B route.
/// Focus is restored only to the currently armed visit's origin.
pub(crate) fn cancel_pending(bp: &mut BigPicture, ctx: &egui::Context,
    owner: VoiceSessionScope, visit: u64) -> bool {
    let key = voice_id("confirmation");
    let frame = ctx.cumulative_frame_nr();
    let picker = ctx.data_mut(|d| {
        let key = voice_id("device-picker");
        let p = d.get_temp::<DevicePicker>(key)?;
        if !p.same_visit(p.view, Some(owner), visit, frame) { return None; }
        d.remove::<DevicePicker>(key);
        d.insert_temp(voice_id("device-picker-dismissed"), frame);
        Some(p)
    });
    if let Some(picker) = picker {
        return_to_row(bp, picker.origin);
        ctx.request_repaint();
        return true;
    }
    let pending = ctx.data_mut(|d| {
        let p = d.get_temp::<Pending>(key)?;
        if !p.valid(p.view, Some(owner), visit, frame) { return None; }
        d.remove::<Pending>(key);
        if matches!(p.action, Confirm::Accept(_)) {
            d.insert_temp(voice_id("invite-dismissed"), frame);
        }
        Some(p)
    });
    let Some(p) = pending else { return false; };
    bp.preferred = Some(p.origin);
    bp.focus.current = bp.preferred;
    true
}

impl Controls {
    fn new(bp: &mut BigPicture, ui: &Ui, f: &Frame, view: View) -> Self {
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
        let (old_picker, dismissed) = ui.ctx().data(|d| (
            d.get_temp::<DevicePicker>(voice_id("device-picker")),
            d.get_temp::<u64>(voice_id("device-picker-dismissed")) == Some(frame),
        ));
        let from_this_visit = old_picker.filter(|p| p.same_visit(view, session, visit, frame));
        let mut device_picker = from_this_visit.filter(|p| pending.is_none() && p.current(&f.app.state));
        if let Some(p) = device_picker.as_mut() { p.seen = frame; }
        if let Some(p) = from_this_visit.filter(|_| device_picker.is_none()) {
            return_to_row(bp, p.origin);
        }
        // Keep the old picker fence even across account, call or page visits.
        // Expired/replaced invite input may not fall through to a new row at
        // the same coordinates. Retire the marker for this entire UI frame,
        // including a repeat layout pass after Controls::finish removed it.
        let expired_invite = pending.is_none() && previous.is_some_and(|p|
            matches!(p.action, Confirm::Accept(_)));
        let block_panel = panel_input_fence(ui.ctx(), frame, old_picker.is_some(),
            old_picker.is_some() && device_picker.is_none(), expired_invite) || dismissed;
        Self { view, session, frame, visit, key, pending, device_picker, block_panel, intent: None, enabled }
    }

    fn activate(&mut self, bp: &mut BigPicture, origin: Id, action: Confirm) {
        let Some(session) = self.session else { return };
        if self.pending.is_some() || self.device_picker.is_some() || self.block_panel || self.intent.is_some() { return; }
        self.pending = Some(Pending { view: self.view, session, action,
            visit: self.visit, armed_frame: self.frame, seen_frame: self.frame, origin });
        bp.preferred = Some(confirmation_id(action, "confirm-cancel"));
        bp.focus.current = bp.preferred;
    }

    fn choose(&mut self, intent: Intent) {
        if self.session.is_some() && self.pending.is_none() && self.device_picker.is_none()
            && !self.block_panel && self.intent.is_none() {
            self.intent = Some(intent);
        }
    }

    fn open_devices(&mut self, ui: &Ui, state: &State, input: bool, origin: Id) {
        let (Some(session), Some(inventory)) = (self.session, state.voice_settings.readback.inventory_revision)
            else { return };
        if self.pending.is_some() || self.intent.is_some() || self.device_picker.is_some() || self.block_panel { return; }
        let picker = DevicePicker { view: self.view, visit: self.visit, session,
            call: call_scope(state), input, inventory, origin, opened: self.frame, armed: self.frame,
            seen: self.frame, page: None };
        if !picker.current(state) { return; }
        self.device_picker = Some(picker);
        self.block_panel = true;
        ui.ctx().request_repaint();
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
            Confirm::Accept(ticket) => {
                panel.text(ui, &target_name(&f.app.state, CallTarget::Friend(ticket.peer)), true);
                t!("Answer in listening mode? Your microphone stays off.")
            }
            Confirm::Microphone(..) => {
                panel.text(ui, t!("Microphone permission"), true);
                t!("Allow others in this call to hear your microphone?")
            }
        };
        let review_visible = panel.review_description(ui, description);
        let cancel = panel.row(bp, ui, confirmation_id(p.action, "confirm-cancel"), t!("Cancel"), None, None, false, true);
        let label = match p.action {
            Confirm::Start(_) | Confirm::JoinRoom(_) => t!("Confirm and start listening"),
            Confirm::Accept(_) => t!("Confirm and answer"),
            Confirm::Microphone(..) => t!("Allow microphone for this call"),
        };
        if cancel {
            cancel_pending(bp, ui.ctx(), p.session, p.visit);
            self.pending = None;
        } else if panel.row(bp, ui, confirmation_id(p.action, "confirm-apply"), label, None, None, false, review_visible)
            && review_visible && p.accept(self.frame) {
            self.pending = None;
            self.intent = Some(Intent::Confirmed(p.action));
            bp.preferred = Some(p.origin);
            bp.focus.current = bp.preferred;
        }
    }

    fn finish(self, ui: &Ui, f: &mut Frame) {
        // No automatic action from rendering, returning focus, or settings readback.
        let live_session = self.session.filter(|session| {
            self.enabled && session_scope(&f.app.state) == Some(*session)
        });
        let pending = self.pending.filter(|p| p.valid(self.view, live_session, self.visit, self.frame));
        let picker = self.device_picker.filter(|p| {
            pending.is_none() && self.intent.is_none()
                && p.same_visit(self.view, live_session, self.visit, self.frame)
                && p.current(&f.app.state)
        });
        ui.ctx().data_mut(|d| {
            match pending {
                Some(p) => { d.insert_temp(self.key, p); }
                None => { d.remove::<Pending>(self.key); }
            }
            let key = voice_id("device-picker");
            match picker {
                Some(p) => { d.insert_temp(key, p); }
                None => { d.remove::<DevicePicker>(key); }
            }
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
        let ptt_ready = client::voice::ptt_config_valid(&state.voice_settings);
        if panel.row(bp, ui, mic_id, t!("Microphone off"), None, Some(t!("Allow microphone")),
            false, enabled && target_allowed(state, call.target) && revision.is_some() && ptt_ready)
            && let Some(revision) = revision {
            controls.activate(bp, mic_id, Confirm::Microphone(scope, revision));
        }
        if !ptt_ready {
            panel.text(ui, t!("Choose a supported push-to-talk key before unmuting"), false);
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
    let mut unique: Vec<_> = entries.iter().filter(|entry| !entry.id.is_empty()
        && counts.get(&entry.id) == Some(&1)).collect();
    // Stable ordinals distinguish equal names without exposing backend IDs.
    unique.sort_by(|a,b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    let mut start = 0;
    while start < unique.len() {
        let name = &unique[start].name;
        let end = start + unique[start..].iter().take_while(|entry| &entry.name == name).count();
        let label = if name.is_empty() { t!("Audio device") } else { name.as_str() };
        for (index, entry) in unique[start..end].iter().enumerate() {
            out.push((Some(entry.id.clone()), if end - start > 1 { format!("{label} ({})", index + 1) }
                else { label.to_string() }));
        }
        start = end;
    }
    out
}

fn device_label<'a>(options: &'a [(Option<String>, String)], selected: &Option<String>) -> &'a str {
    options.iter().find(|(id, _)| id == selected).map_or(t!("Current selection unavailable"), |(_, name)| name)
}

fn device_row(bp: &mut BigPicture, ui: &Ui, panel: &mut Panel, controls: &mut Controls,
    state: &State, input: bool, list: &[AudioDevice], enabled: bool) {
    let Some(session) = controls.session else { return };
    let options = devices(list);
    let settings = &state.voice_settings;
    let readback = settings.readback.device(input);
    let call = call_scope(state);
    let ticket_current = |ticket: VoiceSettingsTicket| ticket.session == session && ticket.call == call;
    let selected = if input { &settings.input } else { &settings.output };
    let pending = readback.pending.as_ref().filter(|(ticket, _)| ticket_current(*ticket));
    let title = if input { t!("Microphone") } else { t!("Speakers or headphones") };
    let reported_unavailable = state.voice.call.as_ref().is_some_and(|c|
        if input { c.mic_problem.is_some() } else { c.speaker_problem.is_some() });
    let verified_name = readback.verified_route.as_ref()
        .filter(|(scope, _)| Some(*scope) == call && !reported_unavailable)
        .map(|(_, id)| device_label(&options, &Some(id.clone())));
    let detail = if let Some((_, target)) = pending {
        format!("{}: {}", t!("Pending"), device_label(&options, target))
    } else if reported_unavailable {
        t!("Unavailable").to_owned()
    } else if let Some(name) = verified_name {
        format!("{}: {name}", t!("Confirmed device"))
    } else if list.is_empty() || !options.iter().any(|(id, _)| id == selected) {
        t!("Current selection unavailable").to_owned()
    } else {
        t!("Select device").to_owned()
    };
    let origin = voice_id((session, if input { "input" } else { "output" }));
    if panel.row(bp, ui, origin, title, Some(&detail), Some(device_label(&options, selected)), false,
        enabled && pending.is_none() && !list.is_empty()) {
        controls.open_devices(ui, state, input, origin);
    }
    if pending.is_none()
        && let Some(receipt) = readback.receipt.as_ref().filter(|r| ticket_current(r.ticket))
    {
        let label = match receipt.outcome {
            VoiceSettingsOutcome::Unavailable => Some(t!("Device or stream unavailable. Kept the previous setting.")),
            VoiceSettingsOutcome::Stale => Some(t!("Voice settings changed. Review and try again.")),
            VoiceSettingsOutcome::Invalid => Some(t!("This voice setting is unavailable.")),
            VoiceSettingsOutcome::Preference => Some(t!("Selected for the next voice connection.")),
            VoiceSettingsOutcome::Applied => None,
        };
        if let Some(label) = label { panel.text(ui, label, false); }
    }
}

fn device_option(bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, id: Id,
    text: &str, selected: bool, scale: f32) -> bool {
    let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
    let p = ui.painter_at(rect.intersect(clip));
    let color = if hit.focused {
        bp.focus.hide_ring();
        p.rect_filled(rect, 0.0, SpPalette::FOCUS_BG);
        egui::Color32::from_rgb(14, 20, 27)
    } else {
        p.rect_filled(rect, 0.0, SpPalette::GREYNEUTRAL_5);
        SpPalette::GREYNEUTRAL_11
    };
    let pad = 14.0 * scale;
    let font = w::font_medium(16.0 * scale);
    paint::line(&p, rect.left_center() + vec2(pad, 0.0), egui::Align2::LEFT_CENTER,
        text, font.clone(), color, (rect.width() - (if selected { 3.5 } else { 2.0 }) * pad).max(1.0));
    if selected {
        paint::line(&p, rect.right_center() - vec2(pad, 0.0), egui::Align2::RIGHT_CENTER,
            "✓", font, color, pad.max(1.0));
    }
    hit.activated && ui.input(|input| input.raw.focused)
}

fn draw_device_picker(bp: &mut BigPicture, ui: &Ui, frame: &Frame, controls: &mut Controls, scale: f32) {
    let Some(mut picker) = controls.device_picker else { return };
    let state = &frame.app.state;
    let Some((inputs, outputs)) = state.voice_devices.as_ref() else { return };
    let options = devices(if picker.input { inputs } else { outputs });
    let current = if picker.input { &state.voice_settings.input } else { &state.voice_settings.output };
    let clip = frame.view.intersect(ui.clip_rect());
    if !clip.is_positive() { return; }
    let step = (48.0 * scale).max(paint::MIN_HIT_TARGET_PX);
    let per_page = ((clip.height() / step).floor() as usize).saturating_sub(4).clamp(1, 8);
    let pages = options.len().div_ceil(per_page);
    let current_index = options.iter().position(|(id, _)| id == current).unwrap_or(0);
    let first = picker.page.is_none();
    let page = picker.page.unwrap_or(current_index / per_page).min(pages - 1);
    if picker.page.is_some_and(|old| old != page) { picker.armed = controls.frame; }
    picker.page = Some(page);
    let items = &options[page * per_page..((page + 1) * per_page).min(options.len())];
    let nav = (page > 0) as usize + (page + 1 < pages) as usize;
    let gap = 2.0 * scale;
    let height = step * (items.len() + nav + 1) as f32 + gap;
    let width = (280.0 * scale).min(clip.width() * 0.85);
    let rect = Rect::from_center_size(clip.center(), vec2(width, height));
    ui.painter_at(clip).rect_filled(clip, 0.0, egui::Color32::from_black_alpha(190));
    let mut top = rect.top();
    let mut next_rect = || {
        let row = Rect::from_min_size(pos2(rect.left(), top), vec2(width, step));
        top += step;
        row
    };
    if first {
        let index = current_index.saturating_sub(page * per_page).min(items.len() - 1);
        return_to_row(bp, picker.id(("endpoint", &items[index].0)));
    }
    let mut selected = None;
    let mut move_page = None;
    let accept = picker.can_apply(controls.frame, state);
    if page > 0 && device_option(bp, ui, next_rect(), clip, picker.id("previous"), t!("Previous"), false, scale) {
        move_page = Some(page - 1);
    }
    for (id, name) in items {
        if device_option(bp, ui, next_rect(), clip, picker.id(("endpoint", id)), name, id == current, scale)
            && selected.is_none() {
            selected = Some(id.clone());
        }
    }
    if page + 1 < pages && device_option(bp, ui, next_rect(), clip, picker.id("next"), t!("Next"), false, scale) {
        move_page = Some(page + 1);
    }
    let cancel = device_option(bp, ui, next_rect().translate(vec2(0.0, gap)), clip,
        picker.id("cancel"), t!("Cancel"), false, scale);
    if accept && cancel {
        controls.device_picker = None;
        return_to_row(bp, picker.origin);
    } else if let Some(next) = move_page.filter(|_| accept) {
        picker.page = Some(next);
        picker.armed = controls.frame;
        controls.device_picker = Some(picker);
        return_to_row(bp, picker.id(("endpoint", &options[next * per_page].0)));
        ui.ctx().request_repaint();
    } else if let Some(selected) = selected.filter(|_| accept) {
        controls.device_picker = None;
        controls.intent = Some(Intent::Device { input: picker.input, selected,
            inventory: picker.inventory, call: picker.call });
        return_to_row(bp, picker.origin);
    } else {
        controls.device_picker = Some(picker);
    }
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
        && let Some(receipt) = s.readback.receipt.as_ref().filter(|r| r.ticket == ticket
            && !matches!(&r.change, VoiceSettingsChange::Input(_) | VoiceSettingsChange::Output(_)))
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
    if let Some((inputs, outputs)) = state.voice_devices.as_ref()
        && s.readback.inventory_revision.is_some() {
        let live = state.voice.call.as_ref().is_none_or(|call| call.phase == CallPhase::InCall);
        if inputs.is_empty() { panel.text(ui, t!("No microphone devices found"), false); }
        if outputs.is_empty() { panel.text(ui, t!("No output devices found"), false); }
        device_row(bp, ui, panel, controls, state, true, inputs, enabled && live && scope_ready);
        if state.voice.call.as_ref().is_some_and(|c| !c.muted) {
            panel.text(ui, t!("Changing microphones revokes microphone permission for this call."), false);
        }
        device_row(bp, ui, panel, controls, state, false, outputs, enabled && live && scope_ready);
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
    let key_ok = client::voice::native_ptt_key_assignable(&s.push_to_talk_key);
    if panel.row(bp, ui, voice_id((session, "ptt")), t!("Push to talk"), None,
        Some(if s.push_to_talk { t!("On") } else { t!("Off") }), false,
        enabled && scope_ready && (s.push_to_talk || key_ok)) {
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
    let next = next_root_ptt_key(&s.push_to_talk_key);
    // Keep a recognizable legacy value visible next to its reason; never echo
    // opaque contents of an unknown stored key.
    let selected = if client::voice::ptt::known(&s.push_to_talk_key) {
        s.push_to_talk_key.as_str()
    } else {
        t!("Unavailable")
    };
    if panel.row(bp, ui, voice_id((session, "ptt-key")), t!("Push-to-talk key"),
        Some(t!("Select next key")), Some(selected), false, enabled && scope_ready && next.is_some())
        && let Some(next) = next {
        controls.choose(Intent::Settings(VoiceSettingsChange::PushToTalkKey(next.to_owned())));
    }
    if !key_ok {
        panel.text(ui, t!("Choose a supported push-to-talk key before unmuting"), false);
    } else if s.push_to_talk {
        panel.text(ui, t!("Hold the chosen key to talk after allowing the microphone."), false);
    }
}

pub(super) fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, friend: Option<SteamId>) -> f32 {
    show_voice(bp, ui, f, top, View::Friend(friend))
}

pub(super) fn show_voice(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, view: View) -> f32 {
    let mut panel = Panel::new(bp, ui, f, top);
    let mut controls = Controls::new(bp, ui, f, view);
    panel.input_blocked = controls.block_panel;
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
            let live: Vec<_> = state.voice.incoming_tickets.iter().copied().filter(|ticket|
                view.includes(CallTarget::Friend(ticket.peer)) && current_invite(state, *ticket)).collect();
            let presentation = voice_id("incoming-ticket-presentation");
            let previous = ui.ctx().data(|d| d.get_temp::<InvitePresentation>(presentation));
            // Newly presented rows must not eat a click/click-equivalent from
            // the removed instance in the same frame. A repeated egui pass
            // also cannot arm a new row sooner than the next real frame.
            let armed_tickets = invite_armed_tickets(view, controls.visit, controls.frame, &live, previous.as_ref());
            for ticket in live.iter().copied() {
                let id = ticket.peer;
                if !incoming.insert(id) { continue; }
                let armed = armed_tickets.contains(&ticket);
                panel.text(ui, &state.persona(id).display_name(), true);
                panel.text(ui, t!("Calling you…"), false);
                let answer_id = voice_id((ticket, "accept"));
                if panel.row(bp, ui, answer_id, t!("Answer"), None, None, false, armed && state.voice.call.is_none()) {
                    controls.activate(bp, answer_id, Confirm::Accept(ticket));
                }
                if panel.row(bp, ui, voice_id((ticket, "decline")), t!("Decline"),
                    None, None, true, armed) {
                    controls.choose(Intent::Decline(ticket));
                }
            }
            // If the compatibility list arrived without a ticket, retain the
            // visible caller, but never authorize a bare friend-ID action.
            for &id in &state.voice.incoming {
                if view.includes(CallTarget::Friend(id)) && is_friend(state, id) && incoming.insert(id) {
                    panel.text(ui, &state.persona(id).display_name(), true);
                    panel.text(ui, t!("Calling you…"), false);
                }
            }
            if previous.as_ref().is_none_or(|(v, visit, frame, tickets, armed)|
                *v != view || *visit != controls.visit || *frame != controls.frame || *tickets != live
                    || *armed != armed_tickets) {
                let needs_next_frame = live != armed_tickets;
                ui.ctx().data_mut(|d| d.insert_temp(presentation, (view, controls.visit, controls.frame, live, armed_tickets)));
                if needs_next_frame { ui.ctx().request_repaint(); }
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
    draw_device_picker(bp, ui, f, &mut controls, panel.scale);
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
    fn ui_w18_replaced_invite_does_not_arm_in_same_input_batch_or_repaint() {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let a = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
        let b = VoiceInviteTicket { voice_chat: 45, generation: 2, ..a };
        let view = View::Friend(Some(9));
        let shown_a = (view, 3, 8, vec![a], vec![a]);
        assert!(invite_armed_tickets(view, 3, 9, &[b], Some(&shown_a)).is_empty());
        let shown_b = (view, 3, 9, vec![b], vec![]);
        assert!(invite_armed_tickets(view, 3, 9, &[b], Some(&shown_b)).is_empty());
        assert_eq!(invite_armed_tickets(view, 3, 10, &[b], Some(&shown_b)), vec![b]);
        assert!(invite_armed_tickets(view, 4, 10, &[b], Some(&shown_b)).is_empty());
        let armed_b = (view, 3, 10, vec![b], vec![b]);
        assert_eq!(invite_armed_tickets(view, 3, 10, &[b], Some(&armed_b)), vec![b]);
        assert!(invite_armed_tickets(view, 3, 10, &[a], Some(&armed_b)).is_empty());
    }

    #[test]
    fn ui_w18_invite_confirmation_and_decline_never_follow_same_friend_replacement() {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let a = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
        let b = VoiceInviteTicket { voice_chat: 45, generation: 2, ..a };
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = session.account;
        state.voice_session_scope = Some(session);
        state.friends.insert(a.peer, Relationship::Friend);
        state.voice.incoming = vec![a.peer];
        state.voice.incoming_tickets = vec![a];
        assert!(confirm_allowed(&state, Confirm::Accept(a), |_| false));
        state.voice.incoming_tickets = vec![b];
        assert_ne!(voice_id((a, "accept")), voice_id((b, "accept")));
        assert_ne!(confirmation_id(Confirm::Accept(a), "confirm-apply"),
            confirmation_id(Confirm::Accept(b), "confirm-apply"));
        assert!(!confirm_allowed(&state, Confirm::Accept(a), |_| false));
        assert!(route(&state, session, Intent::Confirmed(Confirm::Accept(a)), |_| false).is_none());
        assert!(route(&state, session, Intent::Decline(a), |_| false).is_none());
        assert!(matches!(route(&state, session, Intent::Confirmed(Confirm::Accept(b)), |_| false),
            Some(Command::VoiceSessionScoped(actual, VoiceOp::Accept(sent))) if actual == session && sent == b));
        assert!(matches!(route(&state, session, Intent::Decline(b), |_| false),
            Some(Command::VoiceSessionScoped(actual, VoiceOp::Decline(sent))) if actual == session && sent == b));
        state.voice.incoming_tickets.clear();
        assert!(route(&state, session, Intent::Decline(b), |_| false).is_none());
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
    fn ui_w22_root_cycle_only_offers_native_publishable_keys() {
        assert_eq!(next_root_ptt_key("Mouse4"), Some("Mouse5"));
        let mut keys = std::collections::BTreeSet::from(["Mouse4"]);
        let mut current = "Mouse4";
        loop {
            let next = next_root_ptt_key(current).expect("multiple ROOT keys");
            assert!(client::voice::native_ptt_key_assignable(next));
            assert!(!client::voice::ptt::PAD_KEYS.contains(&next));
            if next == "Mouse4" { break; }
            assert!(keys.insert(next), "loop did not return to starting key");
            current = next;
        }
        assert!(keys.contains("V") && keys.contains("Mouse5"));
        assert!(keys.contains(next_root_ptt_key("unrecognized stored key").unwrap()));
        for key in ["A", "Space", "Tab", "F1", "F2"] {
            assert_eq!(keys.contains(key), !cfg!(target_os = "linux"), "{key}");
        }
    }

    #[test]
    fn ui_w22_ptt_permission_rechecks_key_and_rejects_late_scope() {
        let original = scope(7, 4, 2);
        let session = original.session;
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(session);
        state.voice_call_scope = Some(original);
        state.friends.insert(9, Relationship::Friend);
        state.voice.call = Some(Call { target: original.target, phase: CallPhase::InCall, people: Vec::new(),
            muted: true, deaf: false, mic_problem: None, speaker_problem: None });
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.capture = Some((original, 8));
        state.voice_settings.push_to_talk = true;
        state.voice_settings.push_to_talk_key = "Space".into();
        let old = Confirm::Microphone(original, 8);
        assert_eq!(confirm_allowed(&state, old, |_| false), !cfg!(target_os = "linux"));
        assert_eq!(route(&state, session, Intent::Confirmed(old), |_| false).is_some(), !cfg!(target_os = "linux"));
        assert!(settings_allowed(&state, &VoiceSettingsChange::PushToTalk(false)));
        assert_eq!(settings_allowed(&state, &VoiceSettingsChange::PushToTalkKey("A".into())), !cfg!(target_os = "linux"));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::PushToTalkKey("unknown".into())));
        for &key in client::voice::ptt::PAD_KEYS {
            assert_eq!(settings_allowed(&state, &VoiceSettingsChange::PushToTalkKey(key.into())),
                cfg!(all(target_os = "linux", target_arch = "aarch64")) || cfg!(not(target_os = "linux")));
        }
        for key in ["V", "Mouse4", "Mouse5"] {
            assert!(settings_allowed(&state, &VoiceSettingsChange::PushToTalkKey(key.into())));
        }

        // Simulate the actor readback after a supported replacement. The
        // previous confirmation is discarded even in the same call.
        state.voice_settings.push_to_talk_key = "V".into();
        state.voice_settings.readback.capture = Some((original, 9));
        assert!(!confirm_allowed(&state, old, |_| false));
        assert!(route(&state, session, Intent::Confirmed(old), |_| false).is_none());
        let fresh = Confirm::Microphone(original, 9);
        assert!(confirm_allowed(&state, fresh, |_| false));
        assert!(matches!(route(&state, session, Intent::Confirmed(fresh), |_| false),
            Some(Command::VoiceScoped(call, VoiceOp::GrantMicrophone { capture_revision: 9 })) if call == original));

        let replacement = scope(7, 4, 3);
        state.voice_call_scope = Some(replacement);
        state.voice_settings.readback.capture = Some((replacement, 10));
        assert!(!confirm_allowed(&state, fresh, |_| false));
        assert!(route(&state, session, Intent::Confirmed(fresh), |_| false).is_none());
        let relogin = scope(7, 5, 1);
        state.voice_session_scope = Some(relogin.session);
        state.voice_call_scope = Some(relogin);
        state.voice_settings.readback.session = Some(relogin.session);
        state.voice_settings.readback.capture = Some((relogin, 11));
        assert!(route(&state, session, Intent::Confirmed(fresh), |_| false).is_none());
        assert!(route(&state, relogin.session, Intent::Confirmed(fresh), |_| false).is_none());
    }

    #[test]
    fn ui_w08_voice_offline_or_unbound_session_dispatches_nothing() {
        let state = State::default();
        let original = scope(7, 1, 1);
        for intent in [
            Intent::Confirmed(Confirm::Start(CallTarget::Friend(9))),
            Intent::Confirmed(Confirm::Accept(VoiceInviteTicket { session: original.session, peer: 9, voice_chat: 44, generation: 1 })),
            Intent::Decline(VoiceInviteTicket { session: original.session, peer: 9, voice_chat: 44, generation: 1 }),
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
    fn w17_state(target: CallTarget) -> (State, VoiceSessionScope, VoiceCallScope) {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let call = VoiceCallScope { session, generation: 9, target };
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(session);
        state.voice_call_scope = Some(call);
        state.voice.call = Some(Call { target, phase: CallPhase::InCall, people: Vec::new(), muted: true,
            deaf: false, mic_problem: None, speaker_problem: None });
        let endpoints = || ["a", "b", "c"].into_iter()
            .map(|id| AudioDevice { id: id.into(), name: "Same name".into() }).collect();
        state.voice_devices = Some((endpoints(), endpoints()));
        state.voice_settings.input = Some("a".into());
        state.voice_settings.output = Some("a".into());
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.revision = 5;
        state.voice_settings.readback.inventory_revision = Some(5);
        (state, session, call)
    }

    #[test]
    fn ui_w17_picker_retries_same_preference_and_reaches_alternatives_in_both_call_views() {
        for target in [CallTarget::Friend(9), CallTarget::Room { group: 11, room: 12 }] {
            let (state, session, call) = w17_state(target);
            for input in [true, false] {
                for id in [Some("b"), Some("a"), Some("c"), None] {
                    let selected = id.map(str::to_owned);
                    let cmd = route(&state, session, Intent::Device { input, selected: selected.clone(),
                        inventory: 5, call: Some(call) }, |_| false);
                    let criterion = if input { VoiceSettingsChange::Input(selected) }
                        else { VoiceSettingsChange::Output(selected) };
                    assert!(matches!(cmd, Some(Command::VoiceSessionScoped(actual,
                        VoiceOp::ChangeSettings { ticket, change }))
                        if actual == session && ticket.session == session && ticket.call == Some(call)
                            && ticket.revision == 5 && change == criterion));
                }
            }
        }
    }

    #[test]
    fn ui_w18_retired_picker_and_invite_fence_survive_same_frame_second_pass() {
        let ctx=egui::Context::default();
        // A picker may come from a different login/visit; no new focus owner,
        // but the visible panel cannot accept the old edge on either pass.
        assert!(panel_input_fence(&ctx,5,true,true,false));
        assert!(panel_input_fence(&ctx,5,false,false,false));
        assert!(!panel_input_fence(&ctx,6,false,false,false));
        assert!(panel_input_fence(&ctx,6,false,false,true));
        assert!(panel_input_fence(&ctx,6,false,false,false));
        assert!(!panel_input_fence(&ctx,7,false,false,false));
        // The existing explicit B dismissal key is also honored without an old picker.
        ctx.data_mut(|d|d.insert_temp(voice_id("device-picker-dismissed"),7u64));
        assert!(panel_input_fence(&ctx,7,false,false,false));
        assert!(!panel_input_fence(&ctx,8,false,false,false));
    }

    #[test]
    fn ui_w17_picker_rejects_old_frame_list_hotplug_and_account_handoff() {
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        let view = View::Friend(Some(9));
        let picker = DevicePicker { view, visit: 2, session, call: Some(call), input: false, inventory: 5,
            origin: voice_id("test-origin"), opened: 4, armed: 4, seen: 5, page: Some(0) };
        let options = devices(&state.voice_devices.as_ref().unwrap().1);
        assert_ne!(options[1].1, options[2].1);
        assert!(!picker.can_apply(4, &state));
        assert!(picker.can_apply(5, &state));
        assert!(picker.same_visit(view, Some(session), 2, 6));
        assert!(!picker.same_visit(view, Some(session), 2, 7));
        assert!(!picker.same_visit(view, Some(session), 3, 5));

        state.voice_devices.as_mut().unwrap().1[1].id = "replacement".into();
        state.voice_settings.readback.revision = 6;
        state.voice_settings.readback.inventory_revision = Some(6);
        assert!(!picker.can_apply(5, &state));
        let fresh = DevicePicker { inventory: 6, ..picker };
        assert_ne!(picker.id(("endpoint", Some("a"))), fresh.id(("endpoint", Some("a"))));
        let pick = |selected: &str, inventory| Intent::Device { input: false,
            selected: Some(selected.into()), inventory, call: Some(call) };
        assert!(route(&state, session, pick("replacement", 5), |_| false).is_none());
        assert!(route(&state, session, pick("b", 6), |_| false).is_none());
        assert!(route(&state, session, pick("replacement", 6), |_| false).is_some());
        let newer = VoiceSessionScope { epoch: session.epoch + 1, ..session };
        state.voice_session_scope = Some(newer);
        assert!(!picker.same_visit(view, Some(newer), 2, 5));
        assert!(!fresh.current(&state) && !fresh.can_apply(5, &state));
        assert!(route(&state, session, pick("replacement", 6), |_| false).is_none());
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
