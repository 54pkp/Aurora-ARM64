//! Conditional, call-scoped controls for Steam Game Mode's Quick Access drawer.
//! This panel is not a second voice admission or microphone-permission owner.

use client::{Client, Command, State, voice::{LeaveReceipt, LeaveStatus}};
use egui::{Id, Rect, Ui};
use i18n::t;
use ui::icons;
use model::{
    Relationship,
    voice::{
        Call, CallPhase, CallTarget, VoiceCallScope, VoiceInviteTicket, VoiceOp, VoiceRoomTicket, VoiceSessionScope,
        VoiceSettingsChange, VoiceSettingsOutcome,
    },
};

use super::{DrawerRows, qa_caption, steam_qam_field_rect, steam_skin_panels, SteamSkinPalette};
use crate::bigpicture::{focus::offer_reader_label, input, steam_ui::{self, VoiceRoute, primitives, qam::rail}};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum View {
    Call(VoiceCallScope),
    Incoming(Vec<VoiceInviteTicket>),
}

fn call(state: &State) -> Option<(&Call, VoiceCallScope)> {
    let session = steam_ui::voice_session(state)?;
    let call = state.voice.call.as_ref()?;
    let scope = state.voice_call_scope?;
    let valid_target = match scope.target {
        CallTarget::Friend(peer) => peer != 0 && peer != session.account,
        CallTarget::Room { group, room } => group != 0 && room != 0,
    };
    (scope.session == session && scope.generation != 0 && scope.target == call.target && valid_target)
        .then_some((call, scope))
}

impl View {
    pub(super) fn current(state: &State) -> Option<Self> {
        let session = steam_ui::voice_session(state)?;
        if let Some((_, scope)) = call(state) {
            return Some(Self::Call(scope));
        }
        if state.voice.call.is_some() || state.voice_call_scope.is_some() {
            return None; // An incomplete call publication isn't an empty call slot.
        }
        let mut by_peer = std::collections::BTreeMap::new();
        for ticket in state.voice.incoming_tickets.iter().copied().filter(|ticket|
            ticket.identifies(session) && state.friends.get(&ticket.peer) == Some(&Relationship::Friend))
        {
            // The existing review page is peer-scoped. Conflicting tickets for the
            // same peer cannot both identify that page's exact current invitation.
            by_peer.entry(ticket.peer).and_modify(|prior| {
                if *prior != Some(ticket) { *prior = None; }
            }).or_insert(Some(ticket));
        }
        let tickets: Vec<_> = by_peer.into_values().flatten().collect();
        (!tickets.is_empty()).then_some(Self::Incoming(tickets))
    }

    pub(super) fn entry(&self) -> Option<Id> {
        match self {
            Self::Call(scope) => Some(Action::Mute(*scope).id()),
            Self::Incoming(tickets) => tickets.first().map(|&ticket| Action::Review(ticket).id()),
        }
    }
}

// A lease identifies live admission, not the membership publication. Keep
// those independent so a stale roster cannot retire valid local media,
// Mute or Leave on the current call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PartyStamp {
    ticket: VoiceRoomTicket,
    version: u64,
}

fn observed_room(state: &State, session: VoiceSessionScope, group: u64, room: u64)
    -> Option<&model::ChatRoomChannel>
{
    if steam_ui::voice_session(state) != Some(session) { return None; }
    let roster = state.chat_groups.get(&group).filter(|g| g.id == group)?;
    steam_ui::unique_group_voice_channels(roster).find(|channel| channel.id == room)
}

impl PartyStamp {
    fn state_current(self, state: &State, scope: VoiceCallScope) -> bool {
        self.version != 0 && self.ticket.identifies(scope.session)
            && self.ticket.target() == scope.target
            && observed_room(state, scope.session, self.ticket.group, self.ticket.room)
                .is_some_and(|room| room.voice_roster_version == self.version)
    }

    fn observation(self) -> (VoiceRoomTicket, u64) { (self.ticket, self.version) }
}

#[derive(Clone, Copy)]
struct RoomReadback {
    ticket: VoiceRoomTicket,
    roster: Option<PartyStamp>,
}

fn room_readback_with(
    state: &State, session: VoiceSessionScope, group: u64, room: u64,
    mut live_ticket: impl FnMut() -> Option<VoiceRoomTicket>,
    confirmed_count: impl FnOnce(VoiceRoomTicket, &model::ChatRoomChannel) -> Option<usize>,
) -> Option<RoomReadback> {
    if steam_ui::voice_session(state) != Some(session) { return None; }
    let ticket = live_ticket().filter(|t| t.identifies(session)
        && t.group == group && t.room == room)?;
    let roster = observed_room(state, session, group, room).and_then(|observed| {
        (observed.voice_roster_version != 0)
            .then(|| confirmed_count(ticket, observed)).flatten()
            .map(|_| PartyStamp { ticket, version: observed.voice_roster_version })
    });
    // The actor can replace the room while the two independent readouts are
    // sampled. Do not retain even a local live witness across that boundary.
    (live_ticket() == Some(ticket)).then_some(RoomReadback { ticket, roster })
}

fn room_readback(client: &Client, state: &State, session: VoiceSessionScope, group: u64, room: u64)
    -> Option<RoomReadback>
{
    room_readback_with(state, session, group, room,
        || client.voice_room_ticket(session, group, room),
        |ticket, observed| client.voice_room_member_count(ticket, observed))
}

fn reviewed_party_current(client: &Client, state: &State, scope: VoiceCallScope, painted: PartyStamp) -> bool {
    let CallTarget::Room { group, room } = scope.target else { return false; };
    room_readback(client, state, scope.session, group, room)
        .and_then(|readback| readback.roster) == Some(painted)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Action {
    Mute(VoiceCallScope),
    Leave(VoiceCallScope),
    // Stable row/focus identity only; never dispatch this unreviewed value.
    OpenParty(VoiceCallScope),
    OpenPartyReviewed(VoiceCallScope, PartyStamp),
    Review(VoiceInviteTicket),
}

#[derive(Debug)]
enum Resolved {
    Mute(VoiceCallScope),
    Leave(VoiceCallScope),
    Review(VoiceRoute),
}

impl Action {
    fn id(self) -> Id {
        let focus = match self {
            Self::OpenPartyReviewed(scope, _) => Self::OpenParty(scope),
            other => other,
        };
        Id::new(("qam-current-voice-action", focus))
    }

    fn resolve(self, state: &State) -> Option<Resolved> {
        match (self, View::current(state)?) {
            (Self::Mute(expected), View::Call(scope)) if expected == scope =>
                Some(Resolved::Mute(scope)),
            (Self::Leave(expected), View::Call(scope)) if expected == scope =>
                Some(Resolved::Leave(scope)),
            (Self::OpenParty(expected), View::Call(scope)) if expected == scope => {
                let CallTarget::Room { group, room } = scope.target else { return None; };
                // Unlike the general voice route (which deliberately preserves
                // Leave/Mute), People must still name this exact visible channel.
                // The independently published actor lease is rechecked at dispatch.
                observed_room(state, scope.session, group, room)
                    .map(|_| Resolved::Review(VoiceRoute::Group(group)))
            }
            (Self::OpenPartyReviewed(expected, stamp), View::Call(scope))
                if expected == scope && stamp.state_current(state, scope) =>
            {
                Self::OpenParty(scope).resolve(state)
            }
            (Self::Review(expected), View::Incoming(tickets)) if tickets.contains(&expected) => {
                let route = VoiceRoute::Friends(Some(expected.peer));
                steam_ui::voice_route_available(state, route).then_some(Resolved::Review(route))
            }
            _ => None,
        }
    }

    pub(super) fn dispatch(self, client: &Client, state: &State, ui: &Ui, now: f64) -> Option<Effect> {
        let resolved = self.resolve(state)?;
        if matches!(self, Self::OpenParty(_)) { return None; }
        if let Self::OpenPartyReviewed(scope, painted) = self {
            if leave_feedback(ui, scope, now).is_some_and(|status| status.pending) {
                return None;
            }
            // A roster change can keep a lease live. Recheck both the exact
            // ticket and the version that actually owned the presented row.
            if !reviewed_party_current(client, state, scope, painted) { return None; }
        }
        match resolved {
            Resolved::Mute(scope) => {
                input::revoke_voice_input(ui.ctx());
                client::voice::local_monitor::revoke_all();
                // One-way safety action: no SetMuted(false), Grant, Answer or Join.
                client.send(Command::VoiceScoped(scope, VoiceOp::SetMuted(true)));
                Some(Effect::Requested)
            }
            Resolved::Leave(scope) => {
                if leave_feedback(ui, scope, now).is_some_and(|status| status.pending) {
                    return None;
                }
                input::revoke_voice_input(ui.ctx());
                client::voice::local_monitor::revoke_all();
                let receipt = client.try_leave_voice_call(scope);
                let attempt = LeaveAttempt {
                    scope, receipt: receipt.clone(), since: now,
                };
                ui.ctx().data_mut(|d| {
                    d.insert_temp(leave_attempt_id(), attempt);
                    d.insert_temp(shared_leave_attempt_id(), (scope, receipt, now));
                });
                Some(Effect::Requested)
            }
            Resolved::Review(route) => Some(Effect::Review(route)),
        }
    }
}

pub(super) enum Effect { Requested, Review(VoiceRoute) }

#[derive(Clone)]
struct LeaveAttempt {
    scope: VoiceCallScope,
    receipt: Option<LeaveReceipt>,
    since: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LeaveFeedback {
    pending: bool,
    label: &'static str,
}

fn leave_attempt_id() -> Id { Id::new("qam-voice-scoped-leave-attempt") }

fn shared_leave_attempt_id() -> Id { Id::new("bp-voice-shared-leave-attempt") }

fn leave_label(status: LeaveStatus, since: f64, now: f64) -> LeaveFeedback {
    match status {
        LeaveStatus::Rejected => LeaveFeedback {
            pending: false, label: t!("Voice request rejected. Check the current session and retry."),
        },
        // The actor delivered the request locally; the exact call may still be
        // published. Never claim a remote hangup or enable a second request.
        LeaveStatus::ProcessedLocally => LeaveFeedback { pending: true, label: t!("Leave request processed locally. Remote departure not confirmed.") },
        LeaveStatus::Queued | LeaveStatus::Processing
            if now.is_finite() && since.is_finite() && (0.0..4.0).contains(&(now - since)) =>
        {
            LeaveFeedback { pending: true, label: t!("Waiting for confirmation") }
        }
        // The private receipt confirms local delivery only. Never label this
        // "left" or release the same-call latch based on time alone.
        _ => LeaveFeedback { pending: true, label: t!("Not confirmed") },
    }
}

fn leave_feedback(ui: &Ui, scope: VoiceCallScope, now: f64) -> Option<LeaveFeedback> {
    let (feedback, poll) = ui.ctx().data_mut(|d| {
        let key = leave_attempt_id();
        let shared_key = shared_leave_attempt_id();
        let local = d.get_temp::<LeaveAttempt>(key).filter(|attempt| {
            if attempt.scope != scope {
                d.remove::<LeaveAttempt>(key);
                false
            } else {
                true
            }
        });
        let shared = d.get_temp::<(VoiceCallScope, Option<LeaveReceipt>, f64)>(shared_key).filter(|(s, _, _)| {
            if *s != scope {
                d.remove::<(VoiceCallScope, Option<LeaveReceipt>, f64)>(shared_key);
                false
            } else {
                true
            }
        });
        let attempt = match (local, shared) {
            (Some(local), Some((s, receipt, since))) if since >= local.since =>
                LeaveAttempt { scope: s, receipt, since },
            (Some(local), _) => local,
            (None, Some((s, receipt, since))) => LeaveAttempt { scope: s, receipt, since },
            (None, None) => return None,
        };
        let status = attempt.receipt.as_ref().and_then(|r| r.status_for(scope))
            .unwrap_or(LeaveStatus::Rejected);
        let poll = matches!(status, LeaveStatus::Queued | LeaveStatus::Processing)
            || now - attempt.since < 4.0;
        Some((leave_label(status, attempt.since, now), poll))
    })?;
    if poll { ui.ctx().request_repaint_after(std::time::Duration::from_secs(1)); }
    Some(feedback)
}

#[derive(Clone, Copy)]
struct Presentation {
    id: Id,
    owner: Id,
    rect: Rect,
    first: u64,
    last: u64,
    serial: u64,
}

#[derive(Default)]
pub(super) struct Gestures {
    shown: Vec<Presentation>,
    serial: u64,
}

impl Gestures {
    pub(super) fn retire(&mut self) { self.shown.clear(); }

    fn observe(&mut self, id: Id, owner: Id, rect: Rect, frame: u64, visible: bool) -> Option<(Id, bool)> {
        // One entry per actually visible row, at most the current call controls
        // or the currently projected peer invitations. Never reuse press keys.
        self.shown.retain(|row| frame >= row.last && frame.saturating_sub(row.last) <= 1);
        let previous = self.shown.iter().position(|row| row.id == id);
        if let Some(i) = previous {
            let row = &mut self.shown[i];
            if visible && row.owner == owner && row.rect == rect {
                row.last = frame;
                return Some((owner.with(("qam-call-press", row.serial)), frame > row.first));
            }
            self.shown.swap_remove(i);
        }
        if !visible { return None; }
        self.serial = self.serial.checked_add(1)?;
        self.shown.push(Presentation { id, owner, rect, first: frame, last: frame, serial: self.serial });
        Some((owner.with(("qam-call-press", self.serial)), false))
    }
}

struct ActionDetail<'a> {
    visible: &'a str,
    spoken: &'a str,
}

impl<'a> From<&'a str> for ActionDetail<'a> {
    fn from(text: &'a str) -> Self {
        Self { visible: text, spoken: text }
    }
}

fn action_row<'a>(
    rows: &mut DrawerRows<'_>, gestures: &mut Gestures, owner: Id,
    action: Action, label: &str, detail: impl Into<ActionDetail<'a>>, actionable: bool,
    presented: bool, can_act: bool,
) -> Option<Action> {
    let detail = detail.into();
    let id = action.id();
    let rect = steam_qam_field_rect(rows, 48.0);
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    let visible = rail::complete_activity_row(rect, clip).is_some() && rows.ui.is_rect_visible(rect);
    let complete = visible && rows.active && rows.ui.is_visible() && rows.ui.is_enabled()
        && rows.ui.opacity() >= 0.99 && !rows.ui.is_sizing_pass() && !rows.ui.ctx().will_discard();
    // Retain only the already-focused pending Leave row, never a new action
    // or a pointer witness on another row as the receipt changes.
    let full = complete && actionable;
    let focusable = full || complete && rows.focus.current == Some(id) && matches!(action, Action::Leave(_));
    let hit = rows.focus.item(rows.ui, id, rect, if focusable { clip } else { Rect::NOTHING }, rows.place);
    let p = rows.ui.painter().with_clip_rect(rect.intersect(clip));
    steam_skin_panels::paint_qam_action_row(&p, rect, icons::CHAT, label, detail.visible, hit.focused && focusable,
        matches!(action, Action::Leave(_)) && actionable, rows.s, &SteamSkinPalette::steam_deck_dark());
    if hit.focused && focusable {
        let spoken = if detail.spoken.is_empty() { label.to_owned() } else { format!("{label}, {}", detail.spoken) };
        offer_reader_label(rows.ui.ctx(), id, true, &spoken);
    }
    let (press, previously_presented) =
        gestures.observe(id, owner, rect, rows.ui.ctx().cumulative_frame_nr(), full && presented)?;
    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
    let primary = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let down = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on());
    let (pointer_ok, _) = primitives::visible_selection_pointer(
        rows.ui, press, rect, clip, previously_presented && can_act, primary, down,
    );
    let repeated = rows.ui.input(|i| i.raw.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, .. })));
    (can_act && previously_presented && hit.activated && !repeated && rows.focus.last_dir.is_none()
        && (!clicked || pointer_ok)).then_some(action)
}

fn phase_label(phase: CallPhase) -> &'static str {
    match phase {
        CallPhase::Connecting => t!("Connecting…"),
        CallPhase::Ringing => t!("Ringing…"),
        CallPhase::InCall => t!("In voice chat"),
        CallPhase::Reconnecting => t!("Reconnecting audio…"),
    }
}

// Phase is distinct from the independent room/media and Settings receipts.
fn presented_phase(phase: CallPhase, current_media: bool, current_settings: bool) -> &'static str {
    if phase == CallPhase::InCall && (!current_media || !current_settings) {
        t!("Not confirmed")
    } else { phase_label(phase) }
}

// Focus identity remains the scoped Action, but a press witness belongs to the
// phase and live-room presentation observed before activation. Reconnecting can
// keep the scope and row rectangles unchanged while retiring the old UI context.
fn call_action_owner(owner: Id, phase: CallPhase, live_target: bool) -> Id {
    owner.with(("qam-call-phase", phase as u8, live_target))
}

fn fallback_sound_caption(deaf: bool, media_visible: bool) -> Option<&'static str> {
    // Media projection drops off during connect/reconnect. A current call's
    // explicit deafen is still known, but absent media never proves sound is on.
    (deaf && !media_visible).then(|| t!("Sound off"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MicrophoneState {
    Pending,
    Unavailable,
    DeviceChangeUnavailable,
    Unconfirmed,
    PushToTalk,
    Allowed,
    Talking,
}

impl MicrophoneState {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => t!("Pending"),
            Self::Unavailable => t!("Microphone unavailable"),
            Self::DeviceChangeUnavailable => t!("Device or stream unavailable. Kept the previous setting."),
            Self::Unconfirmed => t!("Not confirmed"),
            Self::PushToTalk => t!("Push to talk"),
            Self::Allowed => t!("Microphone allowed for this call"),
            Self::Talking => t!("Talking"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MicrophoneReadout {
    state: Option<MicrophoneState>,
    muted: bool,
}

impl MicrophoneReadout {
    fn read(state: &State, scope: VoiceCallScope, local_talking: Option<bool>) -> Option<Self> {
        let (call, current) = call(state)?;
        if current != scope { return None; }
        let mut readout = Self { state: None, muted: call.muted };
        // The phase caption owns reconnecting/connecting. Preserve deliberate
        // mute on this call, but no stale device, mode or speech from that phase.
        let Some(talking) = local_talking.filter(|_| call.phase == CallPhase::InCall) else { return Some(readout); };
        let settings = &state.voice_settings;
        let rb = &settings.readback;
        let owner = rb.session == Some(scope.session);
        let pending = owner && rb.input_device.pending.as_ref().is_some_and(|(ticket, _)|
            ticket.session == scope.session && ticket.call == Some(scope));
        let verified = owner && rb.capture.is_some_and(|(call, revision)| call == scope && revision != 0)
            && rb.input_device.verified_route.as_ref().is_some_and(|(call, route)|
                *call == scope && !route.is_empty() && settings.input.as_deref().is_none_or(|id| id == route.as_str()));
        // A failed input selection settles in its own actor receipt. It keeps
        // the prior preference but does not restore the capture revoked at the
        // start of a switch. Do not hide that failure behind the mute badge or
        // mistake it for a live microphone fault. New capture proof wins.
        let change_unavailable = owner && !verified && rb.input_device.receipt.as_ref().is_some_and(|receipt|
            receipt.ticket.session == scope.session && receipt.ticket.call == Some(scope)
                && matches!(&receipt.change, VoiceSettingsChange::Input(_))
                && receipt.outcome == VoiceSettingsOutcome::Unavailable);
        use MicrophoneState::*;
        readout.state = if pending { Some(Pending) }
            else if call.mic_problem.is_some() { Some(Unavailable) }
            else if change_unavailable { Some(DeviceChangeUnavailable) }
            else if call.muted { None }
            else if !verified || !settings.input_volume.is_finite() || settings.input_volume <= 0.0
                || !client::voice::ptt_config_valid(settings) { Some(Unconfirmed) }
            else {
                // The scoped media projection already checked the capture and
                // the actor's PTT sample against the current physical key epoch.
                Some(if talking { Talking }
                    else if settings.push_to_talk { PushToTalk } else { Allowed })
            };
        Some(readout)
    }

    fn row_label(self) -> &'static str {
        if self.muted { t!("Muted") } else { "" }
    }

    fn secondary_label(self) -> Option<&'static str> {
        // Keep localized live status out of the narrow badge column and
        // below both safety actions; it cannot shift or acquire a hitbox.
        self.state.map(MicrophoneState::label)
    }
}


fn mic_caption_galley(painter: &egui::Painter, label: &str, width: f32, scale: f32, max_rows: usize) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(label.to_owned(), ui::widgets::font_medium(16.0 * scale),
        SteamSkinPalette::steam_deck_dark().text_secondary, width.max(1.0));
    job.wrap.max_rows = max_rows;
    job.wrap.break_anywhere = true;
    painter.layout_job(job)
}

fn paint_media_caption(rows: &mut DrawerRows<'_>, label: &str, max_rows: usize) {
    let galley = mic_caption_galley(rows.ui.painter(), label, rows.span.span(), rows.s, max_rows);
    let rect = rows.next_rect((galley.size().y / rows.s + 5.0).max(26.0));
    let painter = rows.ui.painter().with_clip_rect(rows.clip.intersect(rect));
    painter.galley(rect.left_top() - galley.rect.min.to_vec2(), galley,
        SteamSkinPalette::steam_deck_dark().text_secondary);
}

fn friend_identity(state: &State, peer: u64) -> Option<(String, String)> {
    if state.friends.get(&peer) != Some(&Relationship::Friend) { return None; }
    let name = state.persona(peer).display_name();
    // Public individual Steam accounts have distinct account IDs. If a scoped
    // peer isn't in that form, keep the full identity rather than aliasing it
    // to the low 32 bits of another account. These are display-only witnesses.
    let account = model::account_id(peer);
    let code = if model::account_to_steam_id(account) == peer {
        format!("#{account}")
    } else {
        format!("#{peer:016X}")
    };
    Some((name, code))
}

fn identity_readout_row(rows: &mut DrawerRows<'_>, name: &str, activity: &str, sound_off: bool) -> Rect {
    let palette = SteamSkinPalette::steam_deck_dark();
    let painter = rows.ui.painter();
    let width = rows.span.span().max(1.0);
    let gap = 12.0 * rows.s;
    let name_color = palette.text_primary;
    let activity_color = if activity == t!("Talking") { palette.accent_blue }
        else { palette.text_secondary };
    let font = ui::widgets::font_medium(16.0 * rows.s);
    let status = if sound_off { format!("{activity} · {}", t!("Sound off")) }
        else { activity.to_owned() };
    let status_line = painter.layout_no_wrap(status.clone(), font.clone(), activity_color);
    let status_width = status_line.size().x;
    let side = status_width + gap + 96.0 * rows.s <= width;

    let layout = |label: &str, color, wrap_width, max_rows| {
        let mut job = egui::text::LayoutJob::simple(label.to_owned(), font.clone(), color, wrap_width);
        job.wrap.max_rows = max_rows;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        painter.layout_job(job)
    };
    let name_width = if side { (width - gap - status_width).max(1.0) } else { width };
    let name = layout(name, name_color, name_width, 2);
    let status = if side { status_line } else { layout(&status, activity_color, width, 2) };
    let (height, status_x, status_y) = if side {
        (name.size().y.max(status.size().y), (width - status_width).max(0.0), 0.0)
    } else {
        (name.size().y + 2.0 * rows.s + status.size().y, 0.0, name.size().y + 2.0 * rows.s)
    };
    let rect = rows.next_rect((height / rows.s + 6.0).max(26.0));
    let clip = rows.clip.intersect(rows.ui.clip_rect()).intersect(rect);
    if !clip.is_positive() || !rows.ui.is_rect_visible(clip) { return rect; }
    let p = rows.ui.painter().with_clip_rect(clip);
    let at = rect.left_top() + egui::vec2(0.0, 3.0 * rows.s);
    p.galley(at - name.rect.min.to_vec2(), name, name_color);
    // Private display names are never registered as QA labels or as action IDs.
    p.galley(at + egui::vec2(status_x, status_y) - status.rect.min.to_vec2(), status, activity_color);
    rect
}

fn paint_playback_caption(rows: &mut DrawerRows<'_>, fallback: &str,
    playback: Option<&(String, Option<String>, Option<&'static str>)>) {
    qa_caption(rows, playback.map_or(fallback, |(label, _, _)| label.as_str()));
    if let Some((_, _, Some(notice))) = playback {
        // A switch failure is not a lost speaker or an input failure. Keep
        // the actual playback label and show a passive, direction-tagged note
        // after the actionable rows.
        paint_media_caption(rows, &format!("{}: {notice}", t!("Speakers or headphones")), 4);
    }
}

fn paint_call_with_rooms(
    rows: &mut DrawerRows<'_>, gestures: &mut Gestures, owner: Id,
    scope: VoiceCallScope, state: &State,
    mut read_room: impl FnMut(VoiceSessionScope, u64, u64) -> Option<RoomReadback>,
    feedback: Option<LeaveFeedback>, presented: bool, can_act: bool, can_open_page: bool,
) -> Option<Action> {
    let (current, current_scope) = call(state)?;
    if current_scope != scope { return None; }
    let leave_pending = feedback.is_some_and(|status| status.pending);
    // Read the room lease once for both identity and media. The call
    // can outlive group membership; only its safety row IDs survive.
    // A pending or locally processed Leave for this exact scope supersedes
    // stale or late InCall media, roster and room navigation, while keeping
    // one-way mute and honest leave feedback without claiming remote exit.
    let room = if !leave_pending {
        match scope.target {
            CallTarget::Room { group, room } => read_room(scope.session, group, room),
            CallTarget::Friend(_) => None,
        }
    } else { None };
    let live_target = !leave_pending && (room.is_some() || matches!(scope.target, CallTarget::Friend(_)));
    let confirmed = room.and_then(|readback| readback.roster)
        .filter(|stamp| stamp.state_current(state, scope));
    let friend = match scope.target {
        CallTarget::Friend(peer) if live_target => friend_identity(state, peer),
        _ => None,
    };
    // Visibility of the exact friend witness is part of the presentation
    // identity. Losing it doesn't disable the current call's safety actions.
    let owner = call_action_owner(owner, current.phase, live_target)
        .with((leave_pending, friend.is_some(), room.map(|r| r.ticket)));
    let party_call = matches!(scope.target, CallTarget::Room { .. });
    let media = (!leave_pending).then(||
        crate::bigpicture::screens::current_call_media(state, scope, |_, _, _| live_target)
    ).flatten();
    qa_caption(rows, if leave_pending {
        t!("Not confirmed")
    } else {
        presented_phase(current.phase, media.is_some(),
            state.voice_settings.readback.session == Some(scope.session))
    });
    if let Some((name, code)) = friend {
        identity_readout_row(rows, &name, &code, false);
    } else if confirmed.is_some()
        && let CallTarget::Room { group, room } = scope.target
        && let Some(name) = crate::bigpicture::screens::qam_party_name(state, group, room)
    {
        qa_caption(rows, &name);
    }
    let mic = MicrophoneReadout::read(state, scope, media.as_ref().map(|m| m.local_talking()))?;
    let playback = media.as_ref().and_then(|_| crate::bigpicture::screens::qam_party_media(state, scope));
    let mute = action_row(rows, gestures, owner, Action::Mute(scope),
        t!("Microphone mute"), mic.row_label(), true, presented, can_act);
    let leave = action_row(rows, gestures, owner, Action::Leave(scope),
        t!("Leave voice chat"), feedback.map_or("", |f| f.label),
        !leave_pending, presented, can_act);
    // Status comes after the safety rows so a device loss/recovery
    // cannot shift the Leave hit target under an active gesture.
    if let Some(status) = feedback { qa_caption(rows, status.label); }
    if let Some(status) = mic.secondary_label() { paint_media_caption(rows, status, 2); }
    if !leave_pending && let Some(status) = fallback_sound_caption(current.deaf, media.is_some()) {
        paint_media_caption(rows, status, 2);
    }
    // Leave stays above optional media details even at 150% and after
    // room retirement. Navigation uses the existing QAM return owner;
    // opening the page never accepts, joins or unmutes a call.
    let party = if party_call {
        let open = if !leave_pending && can_open_page && let Some(stamp) = confirmed {
            let action = Action::OpenPartyReviewed(scope, stamp);
            if action.resolve(state).is_some() {
                // Mute/Leave retain their call scope. A People press must
                // not survive a replaced ticket or same-lease roster version.
                action_row(rows, gestures, owner.with(("qam-party-roster", stamp)), action,
                    t!("People in voice chat"), "", true, presented, can_act)
            } else { None }
        } else { None };
        if let Some(media) = media.as_ref() {
            paint_playback_caption(rows, &media.playback_label(), playback.as_ref());
            for person in media.party_roster_confirmed(state, scope, confirmed.map(PartyStamp::observation)) {
                identity_readout_row(rows, &person.name, person.activity, person.sound_off);
            }
        }
        open
    } else {
        if let Some(media) = media {
            paint_playback_caption(rows, &media.playback_label(), playback.as_ref());
        }
        None
    };
    mute.or(leave).or(party)
}

fn paint_with_rooms(
    rows: &mut DrawerRows<'_>, gestures: &mut Gestures, owner: Id,
    view: &View, state: &State, read_room: impl FnMut(VoiceSessionScope, u64, u64) -> Option<RoomReadback>,
    now: f64, presented: bool, can_act: bool, can_open_page: bool,
) -> Option<Action> {
    // The drawer can retain a previously painted invitation while the actor
    // publishes its replacement/call. Check the exact snapshot before drawing
    // even a passive name or hint, not merely before dispatching its action.
    if View::current(state).as_ref() != Some(view) {
        gestures.retire();
        return None;
    }
    match view {
        View::Call(scope) => {
            let feedback = leave_feedback(rows.ui, *scope, now);
            paint_call_with_rooms(rows, gestures, owner, *scope, state, read_room, feedback,
                presented, can_act, can_open_page)
        }
        View::Incoming(tickets) => {
            let mut selected = None;
            for &ticket in tickets {
                let Some((name, code)) = friend_identity(state, ticket.peer) else { continue; };
                // Keep the identity out of the button's narrow value column:
                // a long name must not elide either the friend code or action.
                let identity = identity_readout_row(rows, &name, &code, false);
                let identity_visible =
                    rail::complete_activity_row(identity, rows.clip.intersect(rows.ui.clip_rect())).is_some();
                let spoken = format!("{name}, {code}");
                let picked = action_row(rows, gestures, owner, Action::Review(ticket),
                    t!("Incoming voice call"), ActionDetail { visible: "", spoken: &spoken },
                    identity_visible, presented, can_act);
                if selected.is_none() { selected = picked; }
            }
            selected
        }
    }
}

// The real drawer supplies the actual independent actor membership readout,
// not a boolean asserting that a room lease alone verifies the occupants.
pub(super) fn paint_live(
    rows: &mut DrawerRows<'_>, gestures: &mut Gestures, owner: Id,
    view: &View, state: &State, client: &Client, now: f64,
    presented: bool, can_act: bool, can_open_page: bool,
) -> Option<Action> {
    paint_with_rooms(rows, gestures, owner, view, state,
        |session, group, room| room_readback(client, state, session, group, room),
        now, presented, can_act, can_open_page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use egui::{Event, Modifiers, PointerButton, RawInput, pos2, vec2};
    use model::voice::VoiceSessionScope;

    fn fixture_room(state: &State, session: VoiceSessionScope, group: u64, room: u64,
        live: bool) -> Option<RoomReadback> {
        if !live { return None; }
        let ticket = VoiceRoomTicket { session, group, room, lease: 1 };
        let roster = observed_room(state, session, group, room)
            .filter(|observed| observed.voice_roster_version != 0)
            .map(|observed| PartyStamp { ticket, version: observed.voice_roster_version });
        Some(RoomReadback { ticket, roster })
    }

    fn paint(
        rows: &mut DrawerRows<'_>, gestures: &mut Gestures, owner: Id, view: &View,
        state: &State, mut live: impl FnMut(VoiceSessionScope, u64, u64) -> bool,
        now: f64, presented: bool, can_act: bool, can_open_page: bool,
    ) -> Option<Action> {
        paint_with_rooms(rows, gestures, owner, view, state,
            |session, group, room| fixture_room(state, session, group, room, live(session, group, room)),
            now, presented, can_act, can_open_page)
    }

    fn paint_call(
        rows: &mut DrawerRows<'_>, gestures: &mut Gestures, owner: Id, scope: VoiceCallScope,
        state: &State, mut live: impl FnMut(VoiceSessionScope, u64, u64) -> bool,
        feedback: Option<LeaveFeedback>, presented: bool, can_act: bool, can_open_page: bool,
    ) -> Option<Action> {
        paint_call_with_rooms(rows, gestures, owner, scope, state,
            |session, group, room| fixture_room(state, session, group, room, live(session, group, room)),
            feedback, presented, can_act, can_open_page)
    }

    fn session() -> (State, VoiceSessionScope) {
        let mut s = State::default();
        s.steam_id = model::account_to_steam_id(1);
        s.phase = client::state::Phase::LoggedIn;
        s.link = client::Link::Online;
        let session = VoiceSessionScope { account: s.steam_id, epoch: 7 };
        s.voice_session_scope = Some(session);
        (s, session)
    }

    fn with_call(s: &mut State, session: VoiceSessionScope, generation: u64, phase: CallPhase) -> VoiceCallScope {
        let target = CallTarget::Room { group: 20, room: 31 };
        let scope = VoiceCallScope { session, target, generation };
        s.voice.call = Some(Call {
            target, phase, people: vec![], muted: false, deaf: false,
            mic_problem: None, speaker_problem: None,
        });
        s.voice_call_scope = Some(scope);
        scope
    }

    #[test]
    fn w53_m33v_qam_keeps_live_playback_and_reports_scoped_output_switch_failure() {
        use model::voice::{VoiceSettingsReceipt, VoiceSettingsTicket};
        const CHILD: &str = "AURORA_M33V_QAM_OUTPUT_NOTICE";
        if std::env::var_os(CHILD).is_none() {
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::w53_m33v_qam_keeps_live_playback_and_reports_scoped_output_switch_failure");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture"]).env(CHILD, "1").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("M33V_QAM_OUTPUT_OK"), "{out:?}");
            return;
        }
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            i18n::set_language(lang);
            for scale in [1.0, 1.5] {
                for is_room in [false, true] {
                    let (mut state, room) = party_fixture();
                    let scope = if is_room { room } else {
                        let peer = state.voice.call.as_ref().unwrap().people[0].steam_id;
                        state.friends.insert(peer, Relationship::Friend);
                        let scope = VoiceCallScope { target: CallTarget::Friend(peer), ..room };
                        state.voice_call_scope = Some(scope);
                        state.voice.call.as_mut().unwrap().target = scope.target;
                        state.voice_settings.readback.output_device.verified_route =
                            Some((scope, "synthetic-out".into()));
                        scope
                    };
                    state.voice_settings.output = Some("synthetic-out".into());
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    let mut textures = FrameTextures::default();
                    let bounds = Rect::from_min_size(pos2(0., 0.), vec2(400., 800.));
                    let theme = super::super::Theme::default();
                    let mut gestures = Gestures::default();
                    let mut focus = crate::bigpicture::focus::Focus::default();
                    let mut frame = |state: &State, scope, live_room, leave| {
                        let mut result = None;
                        let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
                            ..Default::default() }, |ui| {
                            focus.begin(ui, None, false);
                            focus.current = Some(Action::Mute(scope).id());
                            let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                                span: egui::Rangef::new(24., 370.), y: 20., s: scale, active: true,
                                place: crate::bigpicture::focus::Place::Page, open_style: true };
                            result = paint_call(&mut rows, &mut gestures, Id::new("m33v-output"),
                                scope, state, |_, _, _| live_room, leave, true, true, true);
                        });
                        textures.finish(&mut out);
                        assert!(result.is_none(), "passive labels cannot produce an action");
                        assert_eq!(focus.current, Some(Action::Mute(scope).id()));
                        let mut lines = Vec::new();
                        fn read(shape: &egui::Shape, lines: &mut Vec<(String, f32)>) {
                            match shape {
                                egui::Shape::Text(t) => lines.push((t.galley.job.text.clone(), t.pos.y)),
                                egui::Shape::Vec(shapes) => for shape in shapes { read(shape, lines); },
                                _ => {}
                            }
                        }
                        for shape in &out.shapes { read(&shape.shape, &mut lines); }
                        lines
                    };
                    let failure = t!("Device or stream unavailable. Kept the previous setting.");
                    let has = |lines: &[(String, f32)], label: &str| lines.iter()
                        .any(|(text, _)| text.to_uppercase().contains(&label.to_uppercase()));
                    let leave_position = |lines: &[(String, f32)]| lines.iter().find_map(|(text, y)|
                        (text == t!("Leave voice chat")).then_some(*y)).unwrap();
                    let failure_ticket = VoiceSettingsTicket { session: scope.session, call: Some(scope),
                        revision: state.voice_settings.readback.revision, request: 4 };
                    state.voice_settings.readback.output_device.pending =
                        Some((failure_ticket, Some("replacement".into())));
                    let pending = frame(&state, scope, true, None);
                    assert!(has(&pending, t!("Pending")) && !has(&pending, failure));
                    state.voice_settings.readback.output_device.pending = None;
                    let receipt = VoiceSettingsReceipt { ticket: failure_ticket,
                        change: VoiceSettingsChange::Output(Some("replacement".into())),
                        outcome: VoiceSettingsOutcome::Unavailable };
                    state.voice_settings.readback.output_device.receipt = Some(receipt.clone());
                    let failed = frame(&state, scope, true, None);
                    assert!(has(&failed, failure) && has(&failed, &format!("{}: {}", t!("Speakers or headphones"), t!("On"))));
                    assert_eq!(leave_position(&failed), leave_position(&pending));
                    assert!(!has(&failed, t!("Speakers unavailable")) && !has(&failed, "replacement"));
                    state.voice_settings.output_volume = 0.0;
                    let silent = frame(&state, scope, true, None);
                    assert!(has(&silent, failure) && has(&silent, "0%"));
                    state.voice.call.as_mut().unwrap().deaf = true;
                    let deaf = frame(&state, scope, true, None);
                    assert!(has(&deaf, failure) && has(&deaf, t!("Sound off")));
                    state.voice.call.as_mut().unwrap().deaf = false;
                    state.voice_settings.output_volume = 1.0;
                    state.voice.call.as_mut().unwrap().speaker_problem = Some("synthetic fault".into());
                    let lost = frame(&state, scope, true, None);
                    assert!(has(&lost, t!("Speakers unavailable")) && has(&lost, failure));
                    state.voice.call.as_mut().unwrap().speaker_problem = None;

                    let newer = VoiceSettingsTicket { request: 5, ..failure_ticket };
                    state.voice_settings.readback.output_device.pending = Some((newer, None));
                    assert!(!has(&frame(&state, scope, true, None), failure));
                    state.voice_settings.readback.output_device.pending = None;
                    state.voice_settings.readback.output_device.receipt = Some(VoiceSettingsReceipt {
                        ticket: newer, outcome: VoiceSettingsOutcome::Applied, ..receipt.clone()
                    });
                    assert!(!has(&frame(&state, scope, true, None), failure));
                    state.voice_settings.readback.output_device.receipt = Some(receipt);
                    if is_room { assert!(!has(&frame(&state, scope, false, None), failure)); }
                    assert!(!has(&frame(&state, scope, true,
                        Some(leave_label(LeaveStatus::ProcessedLocally, 1., 2.))), failure));
                    let next = VoiceCallScope { generation: scope.generation + 1, ..scope };
                    state.voice_call_scope = Some(next);
                    assert!(!has(&frame(&state, next, true, None), failure));
                }
            }
        }
        println!("M33V_QAM_OUTPUT_OK");
    }

    #[test]
    fn m43p_qam_friend_voice_distinguishes_peers_and_retires_old_painted_actions() {
        const CHILD: &str = "AURORA_M43P_QAM_FRIEND_VOICE";
        if std::env::var_os(CHILD).is_none() {
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::m43p_qam_friend_voice_distinguishes_peers_and_retires_old_painted_actions");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture"]).env(CHILD, "1").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("M43P_QAM_FRIEND_OK"), "{out:?}");
            return;
        }
        i18n::set_language(i18n::Lang::English);
        let (mut state, session) = session();
        state.voice_settings.readback.session = Some(session);
        let account_a = 1_234_567_891;
        let account_b = 1_234_567_892;
        let a = model::account_to_steam_id(account_a);
        let b = model::account_to_steam_id(account_b);
        // Deliberately identical, extremely long nicknames, including a prefix
        // every fixed-width abbreviation would share.
        for peer in [a, b] {
            state.friends.insert(peer, Relationship::Friend);
            state.personas.insert(peer, model::Persona {
                steam_id: peer, nickname: Some("Same long nickname ".repeat(32)),
                ..Default::default()
            });
        }
        let ticket = |peer, generation| VoiceInviteTicket { session, peer, voice_chat: 40 + generation, generation };
        let call_state = |state: &mut State, peer, generation, phase| {
            let scope = with_call(state, session, generation, phase);
            let scope = VoiceCallScope { target: CallTarget::Friend(peer), ..scope };
            state.voice.call.as_mut().unwrap().target = scope.target;
            state.voice_call_scope = Some(scope);
            scope
        };
        let retire_call = |state: &mut State| {
            state.voice.call = None;
            state.voice_call_scope = None;
        };
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut gestures = Gestures::default();
        let theme = super::super::Theme::default();
        let bounds = Rect::from_min_size(pos2(0., 0.), vec2(335., 680.));
        let visible_clip = std::cell::Cell::new(bounds);
        let mut frame = |state: &State, view: &View, select: Option<Action>, events| {
            let mut result = None;
            let mut rect = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(bounds), focused: true, events, ..Default::default()
            }, |ui| {
                if let Some(action) = select { focus.current = Some(action.id()); }
                focus.begin(ui, None, select.is_some());
                let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme,
                    clip: visible_clip.get(), span: egui::Rangef::new(24., 310.), y: 20., s: 1.5,
                    active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
                result = paint(&mut rows, &mut gestures, Id::new("m43p-friend-voice"), view,
                    state, |_, _, _| false, 1., true, true, true);
                rect = match view {
                    View::Call(scope) => gestures.shown.iter().find(|row|
                        row.id == Action::Leave(*scope).id()).map(|row| row.rect),
                    View::Incoming(_) => None,
                };
            });
            textures.finish(&mut out);
            let mut painted = Vec::new();
            fn collect(shape: &egui::Shape, items: &mut Vec<(String, f32)>) {
                match shape {
                    egui::Shape::Text(shape) => items.push((
                        shape.galley.rows.iter().flat_map(|row| row.row.glyphs.iter().map(|g| g.chr))
                            .collect(),
                        shape.pos.y,
                    )),
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes { collect(shape, items); }
                    }
                    _ => {}
                }
            }
            for shape in &out.shapes { collect(&shape.shape, &mut painted); }
            (result, rect, painted)
        };
        let has = |text: &[(String, f32)], label: &str| text.iter().any(|(line, _)| line == label);
        let code_a = format!("#{account_a}");
        let code_b = format!("#{account_b}");
        let a_ticket = ticket(a, 2);
        let b_ticket = ticket(b, 3);
        state.voice.incoming_tickets = vec![b_ticket, a_ticket];
        let inbox = View::current(&state).unwrap();
        let (_, _, incoming) = frame(&state, &inbox, None, vec![]);
        for code in [&code_a, &code_b] { assert!(has(&incoming, code), "{incoming:?}"); }
        assert_eq!(incoming.iter().filter(|(line, _)| line == t!("Incoming voice call")).count(), 2);
        assert_eq!(frame(&state, &inbox, Some(Action::Review(b_ticket)), vec![]).0,
            Some(Action::Review(b_ticket)));
        let clipped_at = incoming.iter().find(|(ink, _)| ink == &code_b).unwrap().1 + 1.0;
        visible_clip.set(Rect::from_min_max(pos2(0., clipped_at), bounds.max));
        assert_eq!(frame(&state, &inbox, Some(Action::Review(b_ticket)), vec![]).0,
            None, "a clipped identity cannot activate the visually exposed Review");
        visible_clip.set(bounds);
        assert_eq!(frame(&state, &inbox, Some(Action::Review(b_ticket)), vec![]).0,
            None, "freshly revealed identity must establish a new press witness");
        state.voice.incoming_tickets.clear();

        let old = call_state(&mut state, a, 5, CallPhase::Connecting);
        let old_view = View::Call(old);
        let (_, rect, connecting) = frame(&state, &old_view, None, vec![]);
        assert!(has(&connecting, &code_a) && !has(&connecting, &code_b), "{connecting:?}");
        assert!(has(&connecting, t!("Microphone mute")) && has(&connecting, t!("Leave voice chat")));
        state.voice.call.as_mut().unwrap().phase = CallPhase::Ringing;
        let (_, _, ringing) = frame(&state, &old_view, None, vec![]);
        assert!(has(&ringing, &code_a) && !has(&ringing, &code_b));
        let point = rect.expect("complete Leave row").center();
        let click = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        frame(&state, &old_view, None, vec![Event::PointerMoved(point), click(true)]);

        let new = call_state(&mut state, b, 6, CallPhase::InCall);
        let new_view = View::Call(new);
        let (release, next_rect, connected) = frame(&state, &new_view, None, vec![click(false)]);
        assert_eq!(next_rect.map(|r| r.center()), Some(point), "same physical hit target");
        assert_eq!(release, None, "old pointer release cannot request new Leave");
        assert!(has(&connected, &code_b) && !has(&connected, &code_a), "{connected:?}");
        assert!(has(&connected, &t!("In voice chat").to_uppercase()) || has(&connected, t!("In voice chat")));
        assert!(has(&connected, t!("Microphone mute")) && has(&connected, t!("Leave voice chat")));
        assert!(Action::Mute(old).resolve(&state).is_none());
        assert!(Action::Leave(old).resolve(&state).is_none());
        assert_eq!(frame(&state, &new_view, Some(Action::Mute(new)), vec![]).0, Some(Action::Mute(new)));
        assert_eq!(frame(&state, &new_view, None, vec![Event::PointerMoved(point), click(true)]).0, None);
        assert_eq!(frame(&state, &new_view, None, vec![click(false)]).0, Some(Action::Leave(new)));

        let (_, _, stale) = frame(&state, &old_view, None, vec![]);
        assert!(stale.is_empty(), "stale frame must not draw either identity");
        retire_call(&mut state);
        assert!(View::current(&state).is_none());
        let (_, _, ended) = frame(&state, &new_view, None, vec![]);
        assert!(ended.is_empty(), "ended call must not leave a stale identity or action");
        assert!(Action::Mute(new).resolve(&state).is_none());
        assert!(Action::Leave(new).resolve(&state).is_none());
        println!("M43P_QAM_FRIEND_OK");
    }

    #[test]
    fn w52_voice_only_projects_current_calls_and_unambiguous_tickets() {
        let (mut s, session) = session();
        let peer = model::account_to_steam_id(2);
        let ticket = VoiceInviteTicket { session, peer, voice_chat: 9, generation: 2 };
        assert_eq!(View::current(&s), None);
        s.friends.insert(peer, Relationship::Friend);
        s.voice.incoming = vec![peer];
        assert_eq!(View::current(&s), None, "a compatibility peer id is not a ticket");
        let foreign = VoiceSessionScope { epoch: 6, ..session };
        s.voice.incoming_tickets = vec![VoiceInviteTicket { session: foreign, ..ticket }];
        assert!(Action::Review(ticket).resolve(&s).is_none());
        s.voice.incoming_tickets.push(ticket);
        assert!(matches!(Action::Review(ticket).resolve(&s),
            Some(Resolved::Review(VoiceRoute::Friends(Some(id)))) if id == peer));
        s.voice.incoming_tickets.push(ticket);
        assert_eq!(View::current(&s), Some(View::Incoming(vec![ticket])));
        let replacement = VoiceInviteTicket { voice_chat: 10, generation: 3, ..ticket };
        s.voice.incoming_tickets.push(replacement);
        assert_eq!(View::current(&s), None, "an ambiguous peer cannot open the wrong review");
        s.voice.incoming_tickets = vec![replacement];
        assert!(Action::Review(ticket).resolve(&s).is_none());
        assert!(matches!(Action::Review(replacement).resolve(&s), Some(Resolved::Review(_))));
        s.friends.remove(&peer);
        assert_eq!(View::current(&s), None);

        for phase in [CallPhase::Connecting, CallPhase::Ringing, CallPhase::InCall, CallPhase::Reconnecting] {
            let scope = with_call(&mut s, session, 5, phase);
            assert_eq!(View::current(&s), Some(View::Call(scope)));
            assert!(matches!(Action::Mute(scope).resolve(&s), Some(Resolved::Mute(current)) if current == scope));
            assert!(matches!(Action::Leave(scope).resolve(&s), Some(Resolved::Leave(current)) if current == scope));
            assert!(Action::Review(replacement).resolve(&s).is_none());
            s.voice.call.as_mut().unwrap().muted = true;
            assert!(matches!(Action::Mute(scope).resolve(&s), Some(Resolved::Mute(current)) if current == scope),
                "only the existing explicit revoke action remains, even on muted readback");
        }

        let previous = s.voice_call_scope.unwrap();
        let newer = with_call(&mut s, session, 6, CallPhase::Reconnecting);
        assert_ne!(newer, previous);
        assert!(Action::Mute(previous).resolve(&s).is_none());
        assert!(Action::Leave(previous).resolve(&s).is_none());
        s.voice_call_scope = None;
        assert_eq!(View::current(&s), None, "torn actor publication is not a current or empty slot");
        let relogin = VoiceSessionScope { epoch: 8, ..session };
        s.voice_session_scope = Some(relogin);
        s.voice_call_scope = Some(newer);
        assert_eq!(View::current(&s), None);
        let fresh = with_call(&mut s, relogin, 1, CallPhase::InCall);
        assert!(Action::Mute(newer).resolve(&s).is_none(), "same account, new transport epoch");
        s.steam_id = model::account_to_steam_id(3);
        assert!(Action::Leave(fresh).resolve(&s).is_none(), "old account's scoped call is read-only");
    }

    #[test]
    fn w52_voice_full_row_press_is_bound_to_painted_call_and_view_at_both_scales() {
        let (mut s, session) = session();
        let old = with_call(&mut s, session, 10, CallPhase::InCall);
        let next = with_call(&mut s, session, 11, CallPhase::Reconnecting);
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut fonts = egui::FontDefinitions::default();
            let roman = fonts.families[&egui::FontFamily::Proportional].clone();
            fonts.families.insert(ui::widgets::font_medium(15.).family, roman);
            ctx.set_fonts(fonts);
            let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 300.0));
            let point = pos2(140.0, 55.0 + 24.0 * scale);
            let cursor = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE };
            let down = || vec![Event::PointerMoved(point), cursor(true)];
            let up = || vec![cursor(false)];
            let mut gestures = Gestures::default();
            let theme = super::super::Theme::default();
            // The drawer owns one Focus across its frames; rebuilding it for
            // every release erases the observed down and correctly retires it.
            let mut focus = crate::bigpicture::focus::Focus::default();
            let actionable = std::cell::Cell::new(true);
            let mut frame = |owner, scope, full, a, events| {
                let mut chosen = None;
                let mut output = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
                    events, ..Default::default() }, |ui| {
                    let action = Action::Leave(scope);
                    focus.current = Some(action.id());
                    focus.begin(ui, None, a);
                    let clip = if full { bounds } else {
                        Rect::from_min_max(bounds.min, pos2(bounds.right(), 78.0))
                    };
                    let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme,
                        clip, span: egui::Rangef::new(52.0, 428.0), y: 55.0, s: scale,
                        active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
                    chosen = action_row(&mut rows, &mut gestures, Id::new(owner),
                        action, "Leave voice chat", "", actionable.get(), true, true);
                    if !actionable.get() { assert_eq!(rows.focus.current, Some(action.id())); }
                });
                textures.finish(&mut output);
                chosen
            };
            assert_eq!(frame(1, old, true, true, vec![]), None, "carried A on entry");
            assert_eq!(frame(1, old, true, true, vec![]), Some(Action::Leave(old)), "fresh controller");
            actionable.set(false);
            assert_eq!(frame(1, old, true, true, vec![]), None, "pending keeps focus but cannot retry");
            actionable.set(true);
            assert_eq!(frame(1, old, true, true, vec![]), None, "rejected request needs a fresh frame");
            assert_eq!(frame(1, old, true, false, down()), None, "touch press isn't execution");
            assert_eq!(frame(1, next, true, false, up()), None, "same room with new call");
            assert_eq!(frame(1, next, false, true, vec![]), None, "partially clipped row cannot respond");
            assert_eq!(frame(1, next, true, false, vec![]), None);
            assert_eq!(frame(1, next, true, false, down()), None);
            assert_eq!(frame(2, next, true, false, up()), None, "new visit doesn't inherit touch");
            assert_eq!(frame(2, next, true, false, down()), None);
            assert_eq!(frame(2, next, true, false, up()), Some(Action::Leave(next)), "fresh same-row touch");
            assert_eq!(frame(2, next, true, false, up()), None, "orphan release cannot repeat leave");
            assert_eq!(frame(2, next, true, false, down()), None);
            let outside = pos2(bounds.right() - 1.0, bounds.bottom() - 1.0);
            assert_eq!(frame(2, next, true, false, vec![Event::PointerMoved(outside),
                Event::PointerMoved(point), cursor(false)]), None, "leaving the row revokes the contact");
            assert_eq!(frame(2, next, true, false, down()), None);
            assert_eq!(frame(2, next, true, false, up()), Some(Action::Leave(next)), "next fresh contact remains usable");
        }
    }

    #[test]
    fn m25j_qam_voice_retires_input_on_same_call_phase_and_room_lease_edges() {
        let (mut state, session) = session();
        let scope = with_call(&mut state, session, 10, CallPhase::InCall);
        let action = Action::Leave(scope);
        let owner = Id::new("same-qam-drawer");
        let rect = Rect::from_min_size(pos2(10., 20.), vec2(300., 48.));
        let mut gestures = Gestures::default();
        let mut observe = |frame, phase, live| {
            gestures.observe(action.id(), call_action_owner(owner, phase, live), rect, frame, true).unwrap()
        };
        let (first, false) = observe(1, CallPhase::InCall, true) else { panic!("carried press on entry"); };
        assert_eq!(observe(2, CallPhase::InCall, true), (first, true));
        let (reconnect, false) = observe(3, CallPhase::Reconnecting, true) else { panic!("old press survived reconnect"); };
        assert_ne!(reconnect, first);
        assert_eq!(observe(4, CallPhase::Reconnecting, true), (reconnect, true));
        let (recovered, false) = observe(5, CallPhase::InCall, true) else { panic!("old press survived recovery"); };
        assert_ne!(recovered, first, "returning to the same phase does not reuse its press key");
        let (retired, false) = observe(6, CallPhase::InCall, false) else { panic!("old press survived lease retirement"); };
        assert_ne!(retired, recovered);
        assert_eq!(observe(7, CallPhase::InCall, false), (retired, true), "fresh safety action remains available");
        assert!(matches!(action.resolve(&state), Some(Resolved::Leave(current)) if current == scope));
        assert_eq!(fallback_sound_caption(true, false), Some(t!("Sound off")));
        assert_eq!(fallback_sound_caption(false, false), None, "no evidence is not sound-on");
        assert_eq!(fallback_sound_caption(true, true), None, "normal media owns the caption");
    }

    fn party_fixture() -> (State, VoiceCallScope) {
        let (mut s, session) = session();
        let scope = with_call(&mut s, session, 10, CallPhase::InCall);
        s.launch_epoch = 3;
        s.chat_groups.insert(20, model::ChatGroup { id: 20, name: "Test party".into(),
            rooms: vec![model::ChatRoomChannel { id: 31, name: "Studio".into(), voice_allowed: true,
                members_in_voice: vec![3], voice_roster_version: 1, ..Default::default() }], ..Default::default() });
        s.voice_settings.output_volume = 1.0;
        s.voice_settings.readback.session = Some(session);
        s.voice_settings.readback.output_device.verified_route = Some((scope, "synthetic-out".into()));
        let peer = model::account_to_steam_id(3);
        s.voice.call.as_mut().unwrap().people.push(model::voice::Participant {
            steam_id: peer, stream_revision: 9, talking: true, ..Default::default() });
        s.personas.insert(peer, model::Persona { steam_id: peer, name: "Synthetic member ".repeat(30),
            ..Default::default() });
        (s, scope)
    }

    fn mic_readout(state: &State, scope: VoiceCallScope, live_room: bool) -> Option<MicrophoneReadout> {
        let media = crate::bigpicture::screens::current_call_media(state, scope, |_, _, _| live_room);
        MicrophoneReadout::read(state, scope, media.as_ref().map(|m| m.local_talking()))
    }

    #[test]
    fn m24r_qam_voice_mute_readback_tracks_only_the_current_capture() {
        use MicrophoneState::*;
        let (mut s, old) = party_fixture();
        let read = |state: &State, scope| mic_readout(state, scope, true).unwrap();
        let check = |state: &State, scope, expected, muted| {
            assert_eq!(read(state, scope), MicrophoneReadout { state: expected, muted });
        };
        let settings = &mut s.voice_settings;
        settings.push_to_talk = true;
        settings.push_to_talk_key = "Mouse4".into();
        settings.input_volume = 1.0;
        settings.readback.capture = Some((old, 7));
        settings.readback.input_device.verified_route = Some((old, "synthetic-in".into()));
        check(&s, old, Some(PushToTalk), false);
        s.voice.call.as_mut().unwrap().people.push(model::voice::Participant {
            steam_id: old.session.account, stream_revision: 8, talking: true, ..Default::default()
        });
        check(&s, old, Some(PushToTalk), false); // actor bit without this press's proof
        s.voice_settings.push_to_talk = false;
        check(&s, old, Some(Talking), false); // the same open-mic sample is current
        s.voice_settings.push_to_talk = true;
        s.voice.call.as_mut().unwrap().muted = true;
        check(&s, old, None, true);
        s.voice.call.as_mut().unwrap().mic_problem = Some("synthetic device fault".into());
        check(&s, old, Some(Unavailable), true);
        assert_eq!(read(&s, old).row_label(), t!("Muted"));
        assert_eq!(read(&s, old).secondary_label(), Some(t!("Microphone unavailable")));
        s.voice_settings.readback.input_device.pending = Some((model::voice::VoiceSettingsTicket {
            session: old.session, call: Some(old), revision: 1, request: 1,
        }, Some("synthetic-replacement".into())));
        check(&s, old, Some(Pending), true);
        s.voice_settings.readback.input_device.pending = None;
        s.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        check(&s, old, None, true);
        assert_eq!(phase_label(CallPhase::Reconnecting), t!("Reconnecting audio…"));
        s.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
        s.voice.call.as_mut().unwrap().muted = false;
        s.voice.call.as_mut().unwrap().mic_problem = None;
        // The actor clears the current route before the reconnect phase.
        // A recovered phase alone must not replay the old speaking sample.
        s.voice_settings.readback.input_device.verified_route = None;
        check(&s, old, Some(Unconfirmed), false);
        s.voice_settings.readback.input_device.verified_route = Some((old, "retired-route".into()));
        let next = VoiceCallScope { generation: old.generation + 1, ..old };
        s.voice_call_scope = Some(next);
        assert!(mic_readout(&s, old, true).is_none());
        check(&s, next, Some(Unconfirmed), false);
        s.voice_settings.readback.input_device.verified_route = Some((next, "synthetic-in".into()));
        check(&s, next, Some(Unconfirmed), false);
        s.voice_settings.readback.capture = Some((next, 0)); // readiness to grant is not live capture
        check(&s, next, Some(Unconfirmed), false);
        s.voice_settings.readback.capture = Some((next, 9));
        s.voice.call.as_mut().unwrap().people.clear();
        check(&s, next, Some(PushToTalk), false);
        s.voice_settings.push_to_talk_key.clear(); // refused/invalid PTT must not look like open mic
        check(&s, next, Some(Unconfirmed), false);
        s.voice_settings.push_to_talk = false;
        check(&s, next, Some(Allowed), false);
        s.voice_settings.input_volume = 0.0;
        check(&s, next, Some(Unconfirmed), false);
        s.voice_settings.input_volume = 1.0;
        assert_eq!(mic_readout(&s, next, false).unwrap().state, None);
        s.link = client::Link::Offline;
        assert!(mic_readout(&s, next, true).is_none());
        s.link = client::Link::Online;
        s.voice_session_scope = Some(VoiceSessionScope { epoch: next.session.epoch + 1, ..next.session });
        assert!(mic_readout(&s, next, true).is_none());
    }


    #[test]
    fn w53_qam_microphone_switch_reports_current_failure_without_replacing_the_call() {
        use model::voice::{Participant, VoiceSettingsReceipt, VoiceSettingsTicket};

        for scale in [1.0, 1.42, 1.5] {
            let (mut state, scope) = party_fixture();
            let peer = model::account_to_steam_id(4);
            state.friends.insert(peer, Relationship::Friend);
            let invite = VoiceInviteTicket { session: scope.session, peer, voice_chat: 12, generation: 5 };
            state.voice.incoming_tickets.push(invite);
            let call = state.voice.call.as_mut().unwrap();
            call.people[0].talking = false;
            call.people.push(Participant { steam_id: scope.session.account, talking: true, ..Default::default() });
            state.voice_settings.input = Some("current-mic".into());
            state.voice_settings.input_volume = 1.0;
            state.voice_settings.readback.capture = Some((scope, 7));
            state.voice_settings.readback.input_device.verified_route = Some((scope, "current-mic".into()));

            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&ctx));
            let bounds = Rect::from_min_size(pos2(0., 0.), vec2(500., 720.));
            let theme = super::super::Theme::default();
            let mut gestures = Gestures::default();
            let mut focus = crate::bigpicture::focus::Focus::default();
            let frame = |state: &State, visit, gestures: &mut Gestures,
                focus: &mut crate::bigpicture::focus::Focus| {
                assert_eq!(View::current(state), Some(View::Call(scope)));
                assert!(Action::Review(invite).resolve(state).is_none());
                let mut output = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
                    ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    let mut rows = DrawerRows { ui, focus, theme: &theme, clip: bounds,
                        span: egui::Rangef::new(32., 416.), y: 20., s: scale, active: true,
                        place: crate::bigpicture::focus::Place::Page, open_style: true };
                    assert!(paint(&mut rows, gestures, Id::new(("w53-mic-switch", visit)),
                        &View::Call(scope), state, |session, group, room|
                            session == scope.session && scope.target == (CallTarget::Room { group, room }),
                        1., true, true, true).is_none());
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                let text = output.shapes.into_iter().filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                    _ => None,
                }).collect::<Vec<_>>();
                // Steam Game Mode qa_caption paints section headers in uppercase.
                let room_upper = "Studio".to_uppercase();
                assert!(text.iter().any(|s| s.contains(room_upper.as_str())), "room identity remains visible");
                assert!(text.iter().any(|s| s.contains(t!("Leave voice chat"))), "the safety action stays available");
                assert!(!text.iter().any(|s| s.contains(t!("Incoming voice call"))));
                text
            };
            let has = |text: &[String], caption: &str| text.iter().any(|label| label == caption);
            let initial = frame(&state, 1, &mut gestures, &mut focus);
            assert!(has(&initial, t!("Talking")));

            let request = VoiceSettingsTicket { session: scope.session, call: Some(scope), revision: 0, request: 4 };
            state.voice.call.as_mut().unwrap().muted = true;
            state.voice_settings.readback.input_device.pending = Some((request, Some("replacement".into())));
            // A retained actor sample or the old route cannot light speaking
            // through the in-flight switch, even before its Settings cleanup.
            let waiting = frame(&state, 1, &mut gestures, &mut focus);
            assert!(has(&waiting, t!("Muted")) && has(&waiting, t!("Pending")));
            assert!(!has(&waiting, t!("Talking")));

            state.voice_settings.readback.input_device.pending = None;
            state.voice_settings.readback.input_device.verified_route = None;
            state.voice_settings.readback.input_device.receipt = Some(VoiceSettingsReceipt {
                ticket: request, change: VoiceSettingsChange::Input(Some("replacement".into())),
                outcome: VoiceSettingsOutcome::Unavailable,
            });
            let failure = t!("Device or stream unavailable. Kept the previous setting.");
            let failed = frame(&state, 1, &mut gestures, &mut focus);
            assert!(has(&failed, t!("Muted")) && has(&failed, failure));
            assert!(!has(&failed, t!("Talking")) && !has(&failed, t!("Pending")));
            assert_eq!(state.voice_settings.input.as_deref(), Some("current-mic"));

            // A new drawer presentation does not own the call or reset its
            // readback. Retire the UI input witnesses, not the actor state.
            gestures.retire();
            focus = crate::bigpicture::focus::Focus::default();
            let reopened = frame(&state, 2, &mut gestures, &mut focus);
            assert!(has(&reopened, t!("Muted")) && has(&reopened, failure));

            state.voice_settings.readback.input_device.receipt.as_mut().unwrap().ticket.call =
                Some(VoiceCallScope { generation: scope.generation - 1, ..scope });
            let stale = frame(&state, 2, &mut gestures, &mut focus);
            assert!(has(&stale, t!("Muted")) && !has(&stale, failure));
            state.voice_settings.readback.input_device.receipt.as_mut().unwrap().ticket = request;
            state.voice.call.as_mut().unwrap().mic_problem = Some("synthetic device fault".into());
            let lost = frame(&state, 2, &mut gestures, &mut focus);
            assert!(has(&lost, t!("Muted")) && has(&lost, t!("Microphone unavailable")));
            assert!(!has(&lost, failure) && !has(&lost, t!("Talking")));

            // Feed recovered actor proof, not a local unmute or a command.
            let call = state.voice.call.as_mut().unwrap();
            call.mic_problem = None;
            call.muted = false;
            call.people.iter_mut().find(|p| p.steam_id == scope.session.account).unwrap().talking = false;
            state.voice_settings.readback.capture = Some((scope, 8));
            state.voice_settings.readback.input_device.verified_route = Some((scope, "current-mic".into()));
            let recovered = frame(&state, 2, &mut gestures, &mut focus);
            assert!(has(&recovered, t!("Microphone allowed for this call")));
            assert!(!has(&recovered, failure) && !has(&recovered, t!("Talking")));
        }
    }

    #[test]
    fn m26c_qam_does_not_light_old_friend_press_in_new_room() {
        use model::voice::{Participant, VoicePttActivity};
        let (mut state, room) = party_fixture();
        let peer = model::account_to_steam_id(3);
        let friend = VoiceCallScope { generation: room.generation - 1, target: CallTarget::Friend(peer), ..room };
        state.friends.insert(peer, Relationship::Friend);
        state.voice_call_scope = Some(friend);
        let settings = &mut state.voice_settings;
        settings.input_volume = 1.0;
        settings.push_to_talk = true;
        settings.push_to_talk_key = "V".into();
        settings.readback.capture = Some((friend, 3));
        settings.readback.input_device.verified_route = Some((friend, "synthetic-in".into()));
        let call = state.voice.call.as_mut().unwrap();
        call.target = friend.target;
        call.people = vec![Participant { steam_id: friend.session.account, talking: true,
            local_ptt_activity: Some(VoicePttActivity {
                call: friend, capture_revision: 3, key: "V", key_epoch: 5,
            }), ..Default::default() }];

        state.link = client::Link::Offline;
        assert!(mic_readout(&state, friend, true).is_none());
        state.link = client::Link::Online;
        state.voice_call_scope = Some(room);
        state.voice.call.as_mut().unwrap().target = room.target;
        state.voice_settings.readback.capture = Some((room, 4));
        state.voice_settings.readback.input_device.verified_route = Some((room, "synthetic-in".into()));
        assert!(mic_readout(&state, friend, true).is_none());
        assert_eq!(mic_readout(&state, room, true).unwrap().state, Some(MicrophoneState::PushToTalk),
            "fresh room capture cannot authenticate the old friend's held-key sample");
        assert!(Action::Leave(friend).resolve(&state).is_none());
        assert!(matches!(Action::Leave(room).resolve(&state), Some(Resolved::Leave(current)) if current == room));

        state.voice_settings.push_to_talk = false;
        assert_eq!(mic_readout(&state, room, true).unwrap().state, Some(MicrophoneState::Allowed),
            "retiring PTT does not turn its cached sample into open-mic speech");
        state.voice.call.as_mut().unwrap().people[0].local_ptt_activity = None;
        assert_eq!(mic_readout(&state, room, true).unwrap().state, Some(MicrophoneState::Talking));
        assert_eq!(mic_readout(&state, room, false).unwrap().state, None,
            "room lease retirement keeps safety actions but never projects speech");
    }

    #[test]
    fn m24r_qam_voice_mute_caption_wraps_after_safety_actions() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(ui::widgets::font_medium(16.).family, fallback);
        ctx.set_fonts(fonts);
        for scale in [1.0, 1.5] {
            let mut out = ctx.run_ui(RawInput::default(), |ui| {
                for text in [t!("Microphone unavailable"), t!("Push to talk"), t!("Not confirmed")] {
                    let galley = mic_caption_galley(ui.painter(), text, 310.0, scale, 2);
                    assert!(galley.size().x <= 310.1);
                    assert!(!galley.elided);
                    assert!(galley.rows.len() <= 2);
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m28o_qam_group_phase_does_not_claim_live_media_after_lease_or_session_loss() {
        let (mut state, scope) = party_fixture();
        let phase = |state: &State, live: bool| {
            let media = crate::bigpicture::screens::current_call_media(state, scope, |_, _, _| live);
            presented_phase(state.voice.call.as_ref().unwrap().phase, media.is_some(),
                state.voice_settings.readback.session == Some(scope.session))
        };
        assert_eq!(phase(&state, true), t!("In voice chat"));
        assert_eq!(phase(&state, false), t!("Not confirmed"));
        state.voice_settings.readback.session = None;
        assert_eq!(phase(&state, true), t!("Not confirmed"));
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert_eq!(phase(&state, false), phase_label(CallPhase::Reconnecting));
        state.voice.call.as_mut().unwrap().deaf = true;
        assert_eq!(fallback_sound_caption(true, false), Some(t!("Sound off")));
        assert!(matches!(Action::Leave(scope).resolve(&state), Some(Resolved::Leave(current)) if current == scope));
    }

    #[test]
    fn m42b_party_action_rechecks_exact_visible_room_independently_of_safety_route() {
        let (mut s, old) = party_fixture();
        let opens = |s: &State, scope| matches!(Action::OpenParty(scope).resolve(s),
            Some(Resolved::Review(VoiceRoute::Group(group)))
                if matches!(scope.target, CallTarget::Room { group: id, .. } if id == group));
        let room = s.chat_groups[&20].rooms[0].clone();
        assert!(opens(&s, old));
        // The call and actor may outlast the UI's permission for this exact
        // channel. Another voice room in this group isn't its replacement.
        s.chat_groups.get_mut(&20).unwrap().rooms[0].id = 32;
        assert!(steam_ui::voice_route_available(&s, VoiceRoute::Group(20)));
        assert!(!opens(&s, old));
        assert!(matches!(Action::Mute(old).resolve(&s), Some(Resolved::Mute(v)) if v == old));
        assert!(matches!(Action::Leave(old).resolve(&s), Some(Resolved::Leave(v)) if v == old));
        s.chat_groups.get_mut(&20).unwrap().rooms.push(room.clone());
        assert!(opens(&s, old));
        // Ambiguous text/voice rows must not enable a People action either.
        let mut text_twin = room.clone();
        text_twin.voice_allowed = false;
        s.chat_groups.get_mut(&20).unwrap().rooms.push(text_twin);
        assert!(!opens(&s, old));

        // Immediate rejoin of another group reusing room 31. Keep even a
        // delayed first-call gesture inert; retain the new call's one-way mute.
        let next = VoiceCallScope { target: CallTarget::Room { group: 21, room: 31 },
            generation: old.generation + 1, ..old };
        s.voice_call_scope = Some(next);
        let call = s.voice.call.as_mut().unwrap();
        call.target = next.target;
        call.muted = true;
        call.phase = CallPhase::Reconnecting;
        s.chat_groups.insert(21, model::ChatGroup {
            id: 21, rooms: vec![room], ..Default::default()
        });
        assert!(!opens(&s, old));
        assert!(Action::Mute(old).resolve(&s).is_none());
        assert!(opens(&s, next), "valid room navigation does not require live audio");
        assert!(matches!(Action::Mute(next).resolve(&s), Some(Resolved::Mute(v)) if v == next));
        assert!(crate::bigpicture::screens::current_call_media(&s, next, |_, _, _| true)
            .is_none(), "late speaking data during reconnect is not current media");
    }

    #[test]
    fn w52_party_overlay_follows_member_and_route_not_cached_channel() {
        use crate::bigpicture::screens::qam_party_media as media;
        let (mut s, scope) = party_fixture();
        let peer = s.voice.call.as_ref().unwrap().people[0].clone();
        let first = media(&s, scope).unwrap();
        assert!(first.1.unwrap().contains("Synthetic member"));
        assert!(first.0.contains(t!("On")));
        let second = model::account_to_steam_id(4);
        s.personas.insert(second, model::Persona { steam_id: second, name: "Second member".into(),
            ..Default::default() });
        s.voice.call.as_mut().unwrap().people[0].steam_id = second;
        s.chat_groups.get_mut(&20).unwrap().rooms[0].members_in_voice = vec![4];
        assert_eq!(media(&s, scope).unwrap().1, Some(format!("{}: Second member", t!("Talking"))));
        s.voice.call.as_mut().unwrap().people.push(model::voice::Participant {steam_id: second, ..peer.clone()});
        assert_eq!(media(&s, scope).unwrap().1, None, "ambiguous duplicate is not a speaker");
        s.voice.call.as_mut().unwrap().people = vec![peer];
        s.chat_groups.get_mut(&20).unwrap().rooms[0].members_in_voice = vec![3];
        s.voice.call.as_mut().unwrap().deaf = true;
        assert_eq!(media(&s, scope), Some((t!("Sound off").to_owned(), None, None)));
        s.voice.call.as_mut().unwrap().deaf = false;
        let new_target = CallTarget::Room {group: 20, room: 32};
        let next = VoiceCallScope { generation: 11, target: new_target, ..scope };
        s.voice.call.as_mut().unwrap().target = new_target;
        s.voice_call_scope = Some(next);
        s.chat_groups.get_mut(&20).unwrap().rooms[0].id = 32;
        assert!(Action::OpenParty(scope).resolve(&s).is_none());
        assert!(media(&s, scope).is_none());
        assert!(media(&s, next).unwrap().1.is_none(), "retired route cannot light the next room");
        s.voice_settings.readback.output_device.verified_route = Some((next, "synthetic-new".into()));
        assert!(media(&s, next).unwrap().1.is_some());
        s.chat_groups.get_mut(&20).unwrap().rooms.clear();
        assert!(media(&s, next).is_none(), "retired membership has safety controls but no media");
        assert!(matches!(Action::Leave(next).resolve(&s), Some(Resolved::Leave(live)) if live == next));
        s.voice_session_scope = None;
        assert!(Action::OpenParty(next).resolve(&s).is_none());
    }

    #[test]
    fn w52_m24e_same_room_rejoin_rejects_retired_mic_playback_and_speaking_receipts() {
        use crate::bigpicture::screens::{current_call_media, qam_party_media};
        let (mut s, old) = party_fixture();
        s.voice_settings.input_volume = 1.0;
        s.voice_settings.readback.capture = Some((old, 7));
        s.voice_settings.readback.input_device.verified_route = Some((old, "synthetic-mic".into()));
        let local = model::voice::Participant { steam_id: old.session.account,
            stream_revision: 10, talking: true, ..Default::default() };
        s.voice.call.as_mut().unwrap().people.push(local);
        let read = |state: &State, scope| current_call_media(state, scope,
            |session, group, room| session == old.session && group == 20 && room == 31);
        assert_eq!(read(&s, old).unwrap().mic_label(), t!("Talking"));
        assert!(qam_party_media(&s, old).unwrap().1.is_some());
        let next = VoiceCallScope { generation: old.generation + 1, ..old };
        s.voice_call_scope = Some(next);
        assert!(read(&s, old).is_none());
        assert!(qam_party_media(&s, old).is_none());
        assert_eq!(read(&s, next).unwrap().mic_label(), t!("Selected, not yet verified"));
        assert!(qam_party_media(&s, next).unwrap().1.is_none());
        // Output-only readback cannot grant microphone or resurrect local speech.
        s.voice_settings.readback.output_device.verified_route = Some((next, "synthetic-out".into()));
        assert_eq!(read(&s, next).unwrap().mic_label(), t!("Selected, not yet verified"));
        s.voice_settings.readback.input_device.verified_route = Some((next, "synthetic-mic".into()));
        assert_eq!(read(&s, next).unwrap().mic_label(), t!("Selected, not yet verified"));
        s.voice_settings.readback.capture = Some((next, 8));
        assert_eq!(read(&s, next).unwrap().mic_label(), t!("Talking"));
        s.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert!(read(&s, next).is_none());
        assert!(qam_party_media(&s, next).is_none());
    }

    #[test]
    fn w52_m24j_party_readouts_are_stable_across_reorder_switch_and_same_room_rejoin() {
        use crate::bigpicture::screens::current_call_media;
        let (mut state, old) = party_fixture();
        let first = state.voice.call.as_ref().unwrap().people[0].steam_id;
        let second = model::account_to_steam_id(4);
        state.personas.insert(second, model::Persona {
            steam_id: second, name: "Synthetic muted member".into(), ..Default::default()
        });
        state.chat_groups.get_mut(&20).unwrap().rooms[0].members_in_voice.push(4);
        state.voice.call.as_mut().unwrap().people.push(model::voice::Participant {
            steam_id: second, stream_revision: 18, talking: true, muted: true,
            ..Default::default()
        });
        let projected = |s: &State, scope| {
            current_call_media(s, scope, |_, _, _| true).map_or_else(Vec::new, |media|
                media.party_roster(s, scope).into_iter()
                    .map(|row| (row.name, row.activity)).collect::<Vec<_>>())
        };
        let expect = projected(&state, old);
        assert_eq!(expect.len(), 2);
        assert_eq!(expect[0].1, t!("Talking"));
        assert_eq!(expect[1].1, t!("Muted"));
        state.voice.call.as_mut().unwrap().people.reverse();
        assert_eq!(projected(&state, old), expect, "wire roster order is not row identity");
        state.voice_settings.output = Some("new-output".into());
        let switched = projected(&state, old);
        assert!(switched[0].0.contains("Synthetic member"));
        assert_eq!(switched[0].1, t!("In voice chat"), "old route cannot light speaking");
        assert_eq!(switched[1], expect[1], "microphone mute is independent");
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert!(projected(&state, old).is_empty());
        let next = VoiceCallScope { generation: old.generation + 1, ..old };
        state.voice_call_scope = Some(next);
        state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
        assert!(projected(&state, old).is_empty(), "same-room rejoin invalidates the old scope");
        assert_ne!(projected(&state, next)[0].1, t!("Talking"));
        state.voice_settings.readback.output_device.verified_route = Some((next, "new-output".into()));
        assert_eq!(projected(&state, next), expect);
        state.voice.call.as_mut().unwrap().people.push(model::voice::Participant {
            steam_id: first, stream_revision: 999, ..Default::default()
        });
        assert_eq!(projected(&state, next), vec![expect[1].clone()], "ambiguous ID never chooses a stream");
    }

    #[test]
    fn m27a_qam_paint_never_replays_an_incoming_hint_after_channel_or_call_switch() {
        let (mut s, session) = session();
        let peer = model::account_to_steam_id(2);
        let ticket = VoiceInviteTicket { session, peer, voice_chat: 9, generation: 2 };
        s.friends.insert(peer, Relationship::Friend);
        s.voice.incoming_tickets.push(ticket);
        let old = View::current(&s).unwrap();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut gestures = Gestures::default();
        let theme = super::super::Theme::default();
        let bounds = Rect::from_min_size(pos2(0., 0.), vec2(500., 720.));
        let mut frame = |state: &State, expected: bool| {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
                ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                    span: egui::Rangef::new(32., 344.), y: 20., s: 1.,
                    active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
                assert!(paint(&mut rows, &mut gestures, Id::new("m27a-voice"), &old, state,
                    |_, _, _| false, 1., true, false, false).is_none());
                assert_eq!(rows.y > 20., expected);
                if !expected { assert!(gestures.shown.is_empty()); }
            });
            textures.finish(&mut out);
        };
        frame(&s, true);
        s.voice.incoming_tickets[0] = VoiceInviteTicket { voice_chat: 10, generation: 3, ..ticket };
        frame(&s, false);
        let _ = with_call(&mut s, session, 4, CallPhase::Connecting);
        frame(&s, false);
        s.voice.call = None;
        s.voice_call_scope = None;
        frame(&s, false);
    }

    #[test]
    fn w52_party_overlay_actual_paint_at_150_and_back_to_game_or_launcher() {
        use crate::bigpicture::{BigPicture, Page, PictureSurface, QamVoiceReturn,
            publish_qam_configure_generation, quick_access::{QuickAccess, Section, SteamRailTab}};
        let bounds = Rect::from_min_size(pos2(0., 0.), vec2(500., 720.));
        for native in [false, true] {
            let (mut s, scope) = party_fixture();
            if native { s.playing = Some(19); s.playing_revision = 5; }
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = crate::bigpicture::focus::Focus::default();
            let mut gestures = Gestures::default();
            let theme = super::super::Theme::default();
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.surface = if native { PictureSurface::Drawer } else { PictureSurface::Launcher };
            if native { publish_qam_configure_generation(&ctx, Some(12)); }
            let old_page = bp.page();
            let before = s.voice.clone();
            let action = Action::OpenParty(scope);
            focus.current = Some(action.id());
            for activate in [false, true] {
                let mut out = ctx.run_ui(RawInput {screen_rect:Some(bounds),focused:true,..Default::default()}, |ui| {
                    focus.begin(ui, None, activate);
                    let mut rows = DrawerRows {ui, focus:&mut focus, theme:&theme, clip:bounds,
                        span:egui::Rangef::new(32., 344.), y:20., s:1.5,
                        active:true,place:crate::bigpicture::focus::Place::Page,open_style:true};
                    let picked = paint(&mut rows, &mut gestures, Id::new("test-party-view"),
                        &View::Call(scope), &s, |session, group, room| session == scope.session && scope.target == (CallTarget::Room { group, room }), 0., true, true, true);
                    if !activate { assert!(picked.is_none()); return; }
                    let expected = fixture_room(&s, scope.session, 20, 31, true).unwrap().roster.unwrap();
                    assert_eq!(picked, Some(Action::OpenPartyReviewed(scope, expected)));
                    let Some(Resolved::Review(route)) = picked.unwrap().resolve(&s) else {panic!("missing group navigation")};
                    let origin = bp.begin_qam_voice(&s, rows.ui.ctx(), route, 1.).expect("QAM to current group");
                    assert_eq!(bp.page(), Page::Voice(scope.session, VoiceRoute::Group(20)));
                    let mut drawer = QuickAccess::new(0., Section::Friends);
                    drawer.steam_mode = true;
                    drawer.sync_voice_view(Some(View::Call(scope)));
                    drawer.select_steam_tab(SteamRailTab::Voice);
                    let visit = drawer.visit;
                    bp.qam_voice_return = Some(QamVoiceReturn {drawer, origin});
                    assert!(bp.return_to_qam_from_voice(&s, rows.ui.ctx(), 2.), "physical B return owner");
                    assert_eq!(bp.page(), old_page);
                    let restored = bp.quick_access.as_ref().expect("original QAM");
                    assert!(restored.voice_active && restored.visit > visit);
                });
                textures.finish(&mut out);
                let talk = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.job.text.starts_with(t!("Talking")) => Some(t),
                    _ => None,
                }).expect("verified live speaker highlight");
                assert!(!talk.galley.elided, "activity is not squeezed by a long name");
                let name = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.job.text.starts_with("Synthetic member") => Some(t),
                    _ => None,
                }).expect("verified live speaker name");
                assert!(name.galley.elided && name.galley.size().x <= 313.);
                assert!(!name.galley.rect.translate(name.pos.to_vec2())
                    .intersects(talk.galley.rect.translate(talk.pos.to_vec2())),
                    "status and name have distinct real galleys");
            }
            // A cached room and the same local stream are not a live room lease.
            // Keep the safety rows, but do not repaint either private identity
            // or participant activity after the admission provider retires.
            let mut retired = ctx.run_ui(RawInput {screen_rect:Some(bounds),focused:true,..Default::default()}, |ui| {
                focus.begin(ui, None, false);
                let mut rows = DrawerRows {ui, focus:&mut focus, theme:&theme, clip:bounds,
                    span:egui::Rangef::new(32., 344.), y:20., s:1.5,
                    active:true,place:crate::bigpicture::focus::Place::Page,open_style:true};
                assert!(paint(&mut rows, &mut gestures, Id::new("test-party-view"),
                    &View::Call(scope), &s, |_, _, _| false, 1., true, true, true).is_none());
            });
            textures.finish(&mut retired);
            let text = retired.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            }).collect::<Vec<_>>();
            assert!(text.iter().any(|label| label.contains(t!("Microphone mute"))));
            assert!(text.iter().any(|label| label.contains(t!("Leave voice chat"))));
            assert!(!text.iter().any(|label| {
                let upper = label.to_uppercase();
                label.contains("Synthetic member") || upper.contains("STUDIO") || upper.contains("TEST PARTY")
                    || label.starts_with(t!("Talking")) || label.contains(t!("People in voice chat"))
            }),
                "retired admission keeps safety controls, not cached identity, activity or roster navigation");
            assert_eq!(s.voice, before, "navigation and B never dial, leave, mute or join");
        }
    }

    #[test]
    fn w52_voice_local_leave_receipt_never_claims_remote_leave_or_moves_to_a_replacement() {
        let (mut s, session) = session();
        let old = with_call(&mut s, session, 10, CallPhase::InCall);
        let replacement = with_call(&mut s, session, 11, CallPhase::InCall);
        assert!(leave_label(LeaveStatus::Queued, 1., 1.2).pending);
        assert!(leave_label(LeaveStatus::Unconfirmed, 1., 99.).pending);
        assert!(!leave_label(LeaveStatus::Rejected, 1., 99.).pending);
        let local = leave_label(LeaveStatus::ProcessedLocally, 1., 99.);
        assert!(local.pending);
        assert_ne!(local.label, leave_label(LeaveStatus::Unconfirmed, 1., 99.).label);
        assert_eq!(local, leave_label(LeaveStatus::ProcessedLocally, 1., 1.));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            ui.ctx().data_mut(|d| d.insert_temp(leave_attempt_id(),
                LeaveAttempt { scope: old, receipt: None, since: 0.0 }));
            assert!(!leave_feedback(ui, old, 5.).unwrap().pending);
            assert_eq!(leave_feedback(ui, replacement, 5.), None);
            assert_eq!(leave_feedback(ui, old, 5.), None, "discarded receipt doesn't return");
        });
        textures.finish(&mut output);
    }

    #[test]
    fn m27u_qam_voice_shared_leave_handoff_and_held_ptt_friend_room_switch() {
        use model::voice::{Participant, VoicePttActivity};
        let (mut state, room) = party_fixture();
        let peer = model::account_to_steam_id(3);
        let friend = VoiceCallScope { generation: room.generation + 1, target: CallTarget::Friend(peer), ..room };
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            // A leave submitted on the full voice page is visible in QAM for the exact call.
            ui.ctx().data_mut(|d| d.insert_temp(shared_leave_attempt_id(),
                (room, Option::<LeaveReceipt>::None, 2.0_f64)));
            let fb = leave_feedback(ui, room, 5.0).expect("shared leave visible in QAM");
            assert!(!fb.pending);
            // Switching to a friend call retires the old room's shared leave attempt.
            assert_eq!(leave_feedback(ui, friend, 5.0), None);
            assert_eq!(leave_feedback(ui, room, 5.0), None, "retired shared leave never returns");
        });
        textures.finish(&mut output);

        // Leaving room while PTT is held and entering a friend call preserves default mute
        // and rejects the old room's held PTT sample even after capture is granted.
        state.friends.insert(peer, Relationship::Friend);
        state.voice_call_scope = Some(friend);
        let call = state.voice.call.as_mut().unwrap();
        call.target = friend.target;
        call.muted = true;
        call.people = vec![Participant {
            steam_id: friend.session.account, talking: true,
            local_ptt_activity: Some(VoicePttActivity {
                call: room, capture_revision: 3, key: "V", key_epoch: 5,
            }),
            ..Default::default()
        }];
        state.voice_settings.push_to_talk = true;
        state.voice_settings.push_to_talk_key = "V".into();
        state.voice_settings.input_volume = 1.0;
        state.voice_settings.readback.capture = Some((friend, 4));
        state.voice_settings.readback.input_device.verified_route = Some((friend, "synthetic-in".into()));
        let muted = mic_readout(&state, friend, true).unwrap();
        assert!(muted.muted && muted.state.is_none());
        state.voice.call.as_mut().unwrap().muted = false;
        let unmuted = mic_readout(&state, friend, true).unwrap();
        assert_eq!(unmuted.state, Some(MicrophoneState::PushToTalk),
            "old room's held PTT sample cannot light speaking after switching to friend call");
    }

    #[test]
    fn qam_pending_leave_precedes_late_call_media() {
        use model::voice::Participant;

        let (mut state, scope) = party_fixture();
        state.voice_settings.input_volume = 1.0;
        state.voice_settings.readback.capture = Some((scope, 7));
        state.voice_settings.readback.input_device.verified_route = Some((scope, "synthetic-in".into()));
        state.voice.call.as_mut().unwrap().people.push(Participant {
            steam_id: scope.session.account, stream_revision: 11, talking: true, ..Default::default()
        });

        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let client = Client::spawn(rt.handle(), std::sync::Arc::new(|_| {}));
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 720.0));
        let theme = super::super::Theme::default();

        let collect_text = |out: &egui::FullOutput| -> Vec<String> {
            out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
                _ => None,
            }).collect()
        };
        // Steam Game Mode qa_caption renders section headers via sp_section_header (uppercase).
        let caption = |label: &str| label.to_uppercase();
        let assert_suppressed = |text: &[String], expected_feedback: &str| {
            let not_confirmed = caption(t!("Not confirmed"));
            let feedback_upper = caption(expected_feedback);
            let in_voice_upper = caption(t!("In voice chat"));
            let talking_upper = caption(t!("Talking"));
            let open_party_upper = caption(t!("People in voice chat"));
            let speakers_upper = caption(t!("Speakers or headphones"));
            assert!(text.iter().any(|s| s == &not_confirmed), "pending leave must not claim active phase");
            assert!(text.iter().any(|s| s.contains(t!("Microphone mute"))), "one-way mute remains visible");
            assert!(text.iter().any(|s| s.contains(t!("Leave voice chat"))), "leave row remains visible");
            assert!(text.iter().any(|s| s == expected_feedback) && text.iter().any(|s| s == &feedback_upper),
                "honest leave feedback must be painted");
            assert!(!text.iter().any(|s| s == t!("In voice chat") || s == &in_voice_upper),
                "late InCall must not paint In voice chat");
            assert!(!text.iter().any(|s| {
                let upper = s.to_uppercase();
                upper.contains("STUDIO") || upper.contains("TEST PARTY")
            }), "pending leave must not paint old room identity");
            assert!(!text.iter().any(|s| s.starts_with(t!("Talking")) || s.to_uppercase().starts_with(talking_upper.as_str())),
                "pending leave must not paint local or remote talking");
            assert!(!text.iter().any(|s| s.contains("Synthetic member") || s.to_uppercase().contains("SYNTHETIC MEMBER")),
                "pending leave must not paint old party roster");
            assert!(!text.iter().any(|s| s.contains(t!("People in voice chat")) || s.to_uppercase().contains(open_party_upper.as_str())),
                "pending leave must not allow opening the old room");
            assert!(!text.iter().any(|s| s.contains(t!("On")) || s.to_uppercase().contains(speakers_upper.as_str())),
                "pending leave must not paint active playback");
        };

        // 1. Same-frame QAM submission -> old Connecting snapshot and late InCall snapshot.
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&ctx));
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut gestures = Gestures::default();

        state.voice.call.as_mut().unwrap().phase = CallPhase::Connecting;
        let mut same_frame_action = None;
        let mut same_frame_out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
            ..Default::default() }, |ui| {
            // Submit Leave, verify duplicate Leave and OpenParty dispatch are blocked in the same frame.
            assert!(matches!(Action::Leave(scope).dispatch(&client, &state, ui, 1.0), Some(Effect::Requested)));
            assert!(Action::Leave(scope).dispatch(&client, &state, ui, 1.0).is_none(),
                "duplicate Leave must be rejected while pending");
            let reviewed = Action::OpenPartyReviewed(scope,
                fixture_room(&state, scope.session, 20, 31, true).unwrap().roster.unwrap());
            assert!(reviewed.dispatch(&client, &state, ui, 1.0).is_none(),
                "OpenParty dispatch must be blocked while Leave is pending");
            // Late InCall arrives before local cancellation settles.
            state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
            focus.current = Some(Action::Leave(scope).id());
            focus.begin(ui, None, true);
            let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                span: egui::Rangef::new(32.0, 344.0), y: 20.0, s: 1.0,
                active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
            same_frame_action = paint(&mut rows, &mut gestures, Id::new("m29k-same-frame"),
                &View::Call(scope), &state, |_, _, _| true, 1.2, true, true, true);
            assert_eq!(rows.focus.current, Some(Action::Leave(scope).id()),
                "pending Leave keeps focus without allowing retry");
        });
        crate::test_textures::finish_frame(&ctx, &mut same_frame_out);
        assert_eq!(same_frame_action, None, "pending Leave cannot re-trigger");
        assert_suppressed(&collect_text(&same_frame_out), t!("Waiting for confirmation"));

        // One-way Mute remains actionable on a fresh frame while Leave is pending.
        focus.current = Some(Action::Mute(scope).id());
        let mut mute_picked = None;
        for activate in [false, true] {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
                ..Default::default() }, |ui| {
                focus.begin(ui, None, activate);
                let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                    span: egui::Rangef::new(32.0, 344.0), y: 20.0, s: 1.0,
                    active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
                mute_picked = paint(&mut rows, &mut gestures, Id::new("m29k-same-frame"),
                    &View::Call(scope), &state, |_, _, _| true, 1.5, true, true, true);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_suppressed(&collect_text(&out), t!("Waiting for confirmation"));
        }
        assert_eq!(mute_picked, Some(Action::Mute(scope)), "one-way Mute remains available");

        // 2. Cross-page submission (shared leave receipt from full voice page) -> late InCall.
        let cross_ctx = egui::Context::default();
        ui::install_fonts(&cross_ctx);
        assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&cross_ctx));
        let shared_receipt = client.try_leave_voice_call(scope).expect("synthetic queued leave receipt");
        let mut cross_focus = crate::bigpicture::focus::Focus::default();
        let mut cross_gestures = Gestures::default();
        let mut cross_out = cross_ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
            ..Default::default() }, |ui| {
            ui.ctx().data_mut(|d| d.insert_temp(shared_leave_attempt_id(),
                (scope, Some(shared_receipt.clone()), 1.0_f64)));
            assert!(Action::Leave(scope).dispatch(&client, &state, ui, 1.2).is_none(),
                "QAM must not submit a duplicate Leave after cross-page submission");
            let reviewed = Action::OpenPartyReviewed(scope,
                fixture_room(&state, scope.session, 20, 31, true).unwrap().roster.unwrap());
            assert!(reviewed.dispatch(&client, &state, ui, 1.2).is_none());
            cross_focus.current = Some(Action::Leave(scope).id());
            cross_focus.begin(ui, None, true);
            let mut rows = DrawerRows { ui, focus: &mut cross_focus, theme: &theme, clip: bounds,
                span: egui::Rangef::new(32.0, 344.0), y: 20.0, s: 1.0,
                active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
            assert!(paint(&mut rows, &mut cross_gestures, Id::new("m29k-cross-page"),
                &View::Call(scope), &state, |_, _, _| true, 1.2, true, true, true).is_none());
        });
        crate::test_textures::finish_frame(&cross_ctx, &mut cross_out);
        assert_suppressed(&collect_text(&cross_out), t!("Waiting for confirmation"));

        // 3. ProcessedLocally receipt -> late InCall never claims remote exit or live media.
        let local_fb = leave_label(LeaveStatus::ProcessedLocally, 1.0, 2.0);
        let mut local_out = cross_ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
            ..Default::default() }, |ui| {
            cross_focus.begin(ui, None, false);
            let mut rows = DrawerRows { ui, focus: &mut cross_focus, theme: &theme, clip: bounds,
                span: egui::Rangef::new(32.0, 344.0), y: 20.0, s: 1.0,
                active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
            assert!(paint_call(&mut rows, &mut cross_gestures, Id::new("m29k-local"),
                scope, &state, |_, _, _| true, Some(local_fb), true, true, true).is_none());
        });
        crate::test_textures::finish_frame(&cross_ctx, &mut local_out);
        assert_suppressed(&collect_text(&local_out),
            t!("Leave request processed locally. Remote departure not confirmed."));

        // 4. Rejection (channel closed while Queued) -> restores only current call evidence.
        drop(rt);
        let rejected_label = t!("Voice request rejected. Check the current session and retry.");
        let mut retired_after_reject = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
            ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                span: egui::Rangef::new(32.0, 344.0), y: 20.0, s: 1.0,
                active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
            assert!(paint(&mut rows, &mut gestures, Id::new("m29k-same-frame"),
                &View::Call(scope), &state, |_, _, _| false, 2.0, true, true, true).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut retired_after_reject);
        let retired_text = collect_text(&retired_after_reject);
        let rejected_upper = caption(rejected_label);
        let not_confirmed_upper = caption(t!("Not confirmed"));
        let in_voice_upper = caption(t!("In voice chat"));
        assert!(retired_text.iter().any(|s| s == rejected_label)
            && retired_text.iter().any(|s| s == &rejected_upper));
        assert!(retired_text.iter().any(|s| s == &not_confirmed_upper));
        assert!(!retired_text.iter().any(|s| {
            let upper = s.to_uppercase();
            s == t!("In voice chat") || upper == in_voice_upper || upper.contains("STUDIO")
                || s.contains("Synthetic member") || s.starts_with(t!("Talking"))
                || s.contains(t!("People in voice chat"))
        }),
            "rejection without live room lease must not fabricate call media or navigation");

        // With live room lease and current verified media, rejection restores current call evidence
        // and requires a fresh frame before Leave can retry.
        focus.current = Some(Action::Leave(scope).id());
        let mut retry_first = None;
        let mut restored_out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
            ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                span: egui::Rangef::new(32.0, 344.0), y: 20.0, s: 1.0,
                active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
            retry_first = paint(&mut rows, &mut gestures, Id::new("m29k-same-frame"),
                &View::Call(scope), &state, |_, _, _| true, 2.1, true, true, true);
        });
        crate::test_textures::finish_frame(&ctx, &mut restored_out);
        assert_eq!(retry_first, None, "rejected Leave needs a fresh frame before retry");
        let restored_text = collect_text(&restored_out);
        assert!(restored_text.iter().any(|s| s == rejected_label)
            && restored_text.iter().any(|s| s == &rejected_upper));
        assert!(restored_text.iter().any(|s| s == &in_voice_upper));
        assert!(restored_text.iter().any(|s| s.contains("STUDIO")));
        assert!(restored_text.iter().any(|s| s.contains("Synthetic member")));
        assert!(restored_text.iter().any(|s| s.starts_with(t!("Talking"))));
        assert!(restored_text.iter().any(|s| s.contains(t!("People in voice chat"))));

        let mut retry_second = None;
        let mut retry_out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
            ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                span: egui::Rangef::new(32.0, 344.0), y: 20.0, s: 1.0,
                active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
            retry_second = paint(&mut rows, &mut gestures, Id::new("m29k-same-frame"),
                &View::Call(scope), &state, |_, _, _| true, 2.2, true, true, true);
        });
        crate::test_textures::finish_frame(&ctx, &mut retry_out);
        assert_eq!(retry_second, Some(Action::Leave(scope)), "fresh retry after rejection succeeds");

        // 5. New call generation retires the old call's leave receipt and projects only its own evidence.
        let next = VoiceCallScope { generation: scope.generation + 1, ..scope };
        state.voice_call_scope = Some(next);
        assert!(Action::Leave(scope).resolve(&state).is_none());
        assert!(Action::OpenParty(scope).resolve(&state).is_none());
        assert!(matches!(Action::Leave(next).resolve(&state), Some(Resolved::Leave(live)) if live == next));
        assert!(matches!(Action::OpenParty(next).resolve(&state), Some(Resolved::Review(VoiceRoute::Group(20)))));
        let mut next_out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
            ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                span: egui::Rangef::new(32.0, 344.0), y: 20.0, s: 1.0,
                active: true, place: crate::bigpicture::focus::Place::Page, open_style: true };
            assert!(paint(&mut rows, &mut gestures, Id::new("m29k-same-frame"),
                &View::Call(next), &state, |_, _, _| true, 2.3, true, true, true).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut next_out);
        let next_text = collect_text(&next_out);
        let waiting_upper = caption(t!("Waiting for confirmation"));
        assert!(!next_text.iter().any(|s| {
            s == rejected_label || s == &rejected_upper
                || s == t!("Waiting for confirmation") || s == &waiting_upper
        }),
            "new generation must not inherit old call leave feedback");
        assert!(!next_text.iter().any(|s| s.starts_with(t!("Talking"))),
            "new generation must not inherit old verified routes to light Talking");
        assert!(next_text.iter().any(|s| s.contains("STUDIO")));
        assert!(next_text.iter().any(|s| s.contains(t!("People in voice chat"))));
    }

    #[test]
    fn m51a_qam_same_channel_late_participant_activity_requires_current_roster() {
        use crate::bigpicture::screens::{current_call_media, qam_party_media};
        let (mut state, scope) = party_fixture();
        let peer = state.voice.call.as_ref().unwrap().people[0].steam_id;
        let other = model::account_to_steam_id(4);
        let call = state.voice.call.as_mut().unwrap();
        call.people[0].deaf = true;
        let project = |s: &State, scope| {
            let media = current_call_media(s, scope, |_, _, _| true).unwrap();
            let rows = media.party_roster(s, scope);
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            (row.activity, row.sound_off, qam_party_media(s, scope).unwrap().1)
        };
        assert_eq!(project(&state, scope).0, t!("Talking"));
        assert!(project(&state, scope).1 && project(&state, scope).2.is_some());

        // The channel's roster removes the remote peer, but the same call and
        // verified output remain live. Late media continues to name that peer.
        let room = state.chat_groups[&20].rooms[0].clone();
        state.chat_groups.insert(21, model::ChatGroup { id: 21, rooms: vec![room],
            ..Default::default() }); // same room id in another group is not a witness
        state.chat_groups.get_mut(&20).unwrap().rooms[0].members_in_voice = vec![4];
        assert_eq!(project(&state, scope), (t!("Not confirmed"), false, None));
        // Same-count replacement and QAM redraw keep safety/identity, not the
        // old member's activity or Sound off. New exact member can light up.
        state.personas.insert(other, model::Persona { steam_id: other, name: "New member".into(),
            ..Default::default() });
        state.voice.call.as_mut().unwrap().people[0].steam_id = other;
        assert_eq!(project(&state, scope).0, t!("Talking"));
        assert!(project(&state, scope).1 && project(&state, scope).2.is_some());
        state.voice.call.as_mut().unwrap().people[0].steam_id = peer;
        assert_eq!(project(&state, scope), (t!("Not confirmed"), false, None));
        state.chat_groups.get_mut(&20).unwrap().rooms[0].members_in_voice.clear();
        assert_eq!(project(&state, scope), (t!("Not confirmed"), false, None));
        assert!(matches!(Action::Leave(scope).resolve(&state), Some(Resolved::Leave(live)) if live == scope));
        assert!(matches!(Action::Mute(scope).resolve(&state), Some(Resolved::Mute(live)) if live == scope));
    }

    // Only the synthetic actor registry and an unconnected command channel are
    // involved. No call, capture, device, network or playback is started.
    #[test]
    fn w53h_qam_actor_roster_replacement_same_lease_retires_people_review() {
        let (mut state, scope) = party_fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let group = state.chat_groups[&20].clone();
        let first = client.test_publish_voice_roster(scope.session, vec![group.clone()]).unwrap();
        state.apply(&first);
        let initial = room_readback(&client, &state, scope.session, 20, 31).unwrap();
        let stamp = initial.roster.expect("actor corroborated initial State");
        let projection = |s: &State, proof: RoomReadback| {
            let media = crate::bigpicture::screens::current_call_media(s, scope, |_, _, _| true).unwrap();
            media.party_roster_confirmed(s, scope, proof.roster.map(PartyStamp::observation))
        };
        assert_eq!(projection(&state, initial)[0].activity, t!("Talking"));
        state.voice.call.as_mut().unwrap().people[0].deaf = true;
        assert!(projection(&state, initial)[0].sound_off);
        let old_action = Action::OpenPartyReviewed(scope, stamp);
        assert!(old_action.resolve(&state).is_some());
        let mut successor = group.clone();
        successor.rooms[0].members_in_voice = vec![4];
        let next = client.test_publish_voice_roster(scope.session, vec![successor]).unwrap();
        let lag = room_readback(&client, &state, scope.session, 20, 31).unwrap();
        assert_eq!(lag.ticket, initial.ticket, "same lease, same headcount, different occupants");
        assert!(lag.roster.is_none());
        let rows = projection(&state, lag);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].activity, t!("Not confirmed"));
        assert!(!rows[0].sound_off);
        assert!(Action::Mute(scope).resolve(&state).is_some());
        assert!(Action::Leave(scope).resolve(&state).is_some());
        assert!(mic_readout(&state, scope, true).is_some());
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            assert!(old_action.dispatch(&client, &state, ui, 1.).is_none(),
                "State-only resolve is insufficient for a carried People press");
        });
        textures.finish(&mut out);
        state.apply(&next);
        let fresh = room_readback(&client, &state, scope.session, 20, 31).unwrap();
        assert_eq!(fresh.ticket, initial.ticket);
        let fresh_stamp = fresh.roster.expect("merged State is current");
        assert_ne!(fresh_stamp, stamp);
        assert!(old_action.resolve(&state).is_none());
        // The departed call person remains passive, not a confirmed member.
        assert_eq!(projection(&state, fresh)[0].activity, t!("Not confirmed"));
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            assert!(matches!(Action::OpenPartyReviewed(scope, fresh_stamp)
                .dispatch(&client, &state, ui, 2.), Some(Effect::Review(_))));
        });
        textures.finish(&mut out);
        // Identical name/IDs after a leave and rejoin must not revive old State.
        let _ = client.test_publish_voice_roster(scope.session, Vec::new()).unwrap();
        let rejoin = client.test_publish_voice_roster(scope.session,
            vec![state.chat_groups[&20].clone()]).unwrap();
        let renewed_lag = room_readback(&client, &state, scope.session, 20, 31).unwrap();
        assert_ne!(renewed_lag.ticket, initial.ticket);
        assert!(renewed_lag.roster.is_none());
        state.apply(&rejoin);
        let renewed = room_readback(&client, &state, scope.session, 20, 31).unwrap();
        assert_ne!(renewed.roster.unwrap(), fresh_stamp);
        let other = VoiceSessionScope { epoch: scope.session.epoch + 1, ..scope.session };
        let _ = client.test_publish_voice_roster(other, vec![group]).unwrap();
        assert!(room_readback(&client, &state, scope.session, 20, 31).is_none());
        assert!(rx.try_recv().is_err(), "roster readout/Review must send no commands");
    }

    #[test]
    fn w53h_qam_room_readback_rejects_lease_replacement_during_sample() {
        let (mut state, scope) = party_fixture();
        let ticket = VoiceRoomTicket { session: scope.session, group: 20, room: 31, lease: 1 };
        let replacement = VoiceRoomTicket { lease: 2, ..ticket };
        let mut reads = [Some(ticket), Some(replacement)].into_iter();
        assert!(room_readback_with(&state, scope.session, 20, 31,
            || reads.next().flatten(), |_, _| Some(1)).is_none());
        let lag = room_readback_with(&state, scope.session, 20, 31,
            || Some(ticket), |_, _| None).unwrap();
        assert_eq!(lag.ticket, ticket);
        assert!(lag.roster.is_none());
        state.chat_groups.get_mut(&20).unwrap().rooms[0].voice_roster_version = 0;
        let zero = room_readback_with(&state, scope.session, 20, 31,
            || Some(ticket), |_, _| panic!("zero version is not a receipt")).unwrap();
        assert!(zero.roster.is_none());
        state.voice_session_scope = None;
        assert!(room_readback_with(&state, scope.session, 20, 31,
            || Some(ticket), |_, _| panic!("old session is not a receipt")).is_none());
    }

    #[test]
    fn w53h_qam_actual_paint_uses_actor_roster_but_keeps_local_safety() {
        let (mut state, scope) = party_fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let group = state.chat_groups[&20].clone();
        state.apply(&client.test_publish_voice_roster(scope.session, vec![group.clone()]).unwrap());
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut gestures = Gestures::default();
        let theme = super::super::Theme::default();
        let bounds = Rect::from_min_size(pos2(0., 0.), vec2(500., 880.));
        let mut frame = |s: &State, scale| {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
                ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                    span: egui::Rangef::new(24., 470.), y: 20., s: scale, active: true,
                    place: crate::bigpicture::focus::Place::Page, open_style: true };
                assert!(paint_live(&mut rows, &mut gestures, Id::new("w53h-party-roster"),
                    &View::Call(scope), s, &client, 1., true, true, true).is_none());
            });
            textures.finish(&mut out);
            let mut labels = Vec::new();
            fn collect(shape: &egui::Shape, labels: &mut Vec<String>) {
                match shape {
                    egui::Shape::Text(t) => labels.push(t.galley.job.text.clone()),
                    egui::Shape::Vec(shapes) => for shape in shapes { collect(shape, labels); },
                    _ => {}
                }
            }
            for shape in &out.shapes { collect(&shape.shape, &mut labels); }
            labels
        };
        let contains = |labels: &[String], needle: &str| labels.iter().any(|s|
            s.to_uppercase().contains(&needle.to_uppercase()));
        for scale in [1.0, 1.5] {
            let labels = frame(&state, scale);
            assert!(contains(&labels, "Studio"));
            assert!(contains(&labels, t!("People in voice chat")));
            assert!(contains(&labels, t!("Talking")));
        }
        let mut next = group;
        next.rooms[0].members_in_voice = vec![4];
        let event = client.test_publish_voice_roster(scope.session, vec![next]).unwrap();
        for scale in [1.0, 1.5] {
            let labels = frame(&state, scale);
            assert!(!contains(&labels, "Studio"));
            assert!(!contains(&labels, t!("People in voice chat")));
            assert!(!contains(&labels, t!("Talking")));
            assert!(contains(&labels, t!("Not confirmed")));
            assert!(contains(&labels, t!("Microphone mute")));
            assert!(contains(&labels, t!("Leave voice chat")));
            assert!(contains(&labels, t!("Speakers or headphones")));
        }
        state.apply(&event);
        assert!(contains(&frame(&state, 1.0), t!("People in voice chat")));
        assert!(rx.try_recv().is_err());
    }


    /// Real detached actor receipt trace; no runner, login, transport, media
    /// device or user state. The only two queued commands are explicit test Leave.
    #[test]
    fn w53m_parent_qam_shared_leave_lifecycle_with_lease_and_replacement() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut gestures = Gestures::default();
        let theme = super::super::Theme::default();
        let bounds = Rect::from_min_size(pos2(0., 0.), vec2(500., 880.));
        let owner = Id::new("w53m-parent-roster-leave");
        let mut prior = None::<(State, VoiceCallScope)>;
        let mut visited = Vec::new();
        let contains = |labels: &[String], text:&str| labels.iter().any(|line|
            line.to_uppercase().contains(&text.to_uppercase()));
        let mut now = 0.0_f64;
        client::voice::replay_group_page_leave(|step, client, scope| {
            visited.push(step);
            let CallTarget::Room { group, room } = scope.target else { panic!("room fixture") };
            if matches!(step, "submit" | "replacement") {
                let (mut state, _) = party_fixture();
                state.steam_id = scope.session.account;
                state.voice_session_scope = Some(scope.session);
                state.voice_call_scope = Some(scope);
                state.voice.call.as_mut().unwrap().target = scope.target;
                state.voice_settings.readback.session = Some(scope.session);
                state.voice_settings.readback.output_device.verified_route = Some((scope, "synthetic-out".into()));
                state.voice_settings.input_volume = 1.0;
                state.voice_settings.readback.capture = Some((scope, 7));
                state.voice_settings.readback.input_device.verified_route = Some((scope, "synthetic-in".into()));
                state.chat_groups.clear();
                // The existing Engine test trace publishes a live lease only.
                // Never call the Custom-only roster publisher on this client.
                // The companion paint test exercises real corroborated membership.
                state.chat_groups.insert(group, model::ChatGroup {
                    id: group, name: "Synthetic party".into(), rooms: vec![model::ChatRoomChannel {
                        id: room, name: "Studio".into(), voice_allowed: true,
                        members_in_voice: vec![3], ..Default::default()
                    }], ..Default::default()
                });
                let proof = room_readback(client, &state, scope.session, group, room)
                    .expect("synthetic live lease");
                assert!(proof.roster.is_none(), "lease-only fixture is not a membership publication");
                if step == "replacement" {
                    let (_, old) = prior.as_ref().unwrap();
                    assert_ne!(*old, scope);
                    let mut out = ctx.run_ui(RawInput::default(), |ui| {
                        assert!(Action::Leave(*old).dispatch(client, &state, ui, now).is_none());
                        assert!(leave_feedback(ui, scope, now).is_none(), "old shared receipt must retire");
                    });
                    textures.finish(&mut out);
                }
                prior = Some((state, scope));
            }
            let (state, current) = prior.as_mut().unwrap();
            assert_eq!(*current, scope);
            let pending = matches!(step, "queued" | "processed" | "revoked");
            let expected = match step {
                "queued" => Some(t!("Waiting for confirmation")),
                "processed" | "revoked" => Some(t!("Leave request processed locally. Remote departure not confirmed.")),
                "rejected" | "retry" => Some(t!("Voice request rejected. Check the current session and retry.")),
                _ => None,
            };
            let mut frame = |selected: Action, activate: bool, dispatch: bool| {
                now += 0.1;
                let mut picked = None;
                let mut result = None;
                let mut out = ctx.run_ui(RawInput {
                    screen_rect: Some(bounds), focused: true, time: Some(now), ..Default::default()
                }, |ui| {
                    let feedback = leave_feedback(ui, scope, now);
                    assert_eq!(feedback.map(|f| f.pending), expected.map(|_| pending), "{step}");
                    assert_eq!(feedback.map(|f| f.label), expected, "{step}");
                    focus.current = Some(selected.id());
                    focus.begin(ui, None, activate);
                    let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                        span: egui::Rangef::new(24., 470.), y: 20., s: 1.5, active: true,
                        place: crate::bigpicture::focus::Place::Page, open_style: true };
                    picked = paint_live(&mut rows, &mut gestures, owner, &View::Call(scope),
                        state, client, now, true, true, true);
                    if pending {
                        assert!(Action::Leave(scope).dispatch(client, state, ui, now).is_none());
                        assert!(Action::OpenParty(scope).dispatch(client, state, ui, now).is_none());
                    }
                    if dispatch {
                        assert_eq!(picked, Some(Action::Leave(scope)));
                        result = picked.unwrap().dispatch(client, state, ui, now);
                        let shared = ui.ctx().data(|d|
                            d.get_temp::<(VoiceCallScope, Option<LeaveReceipt>, f64)>(shared_leave_attempt_id())).unwrap();
                        assert_eq!(shared.0, scope);
                        assert_eq!(shared.1.as_ref().unwrap().status_for(scope), Some(LeaveStatus::Queued));
                    }
                });
                textures.finish(&mut out);
                let mut labels = Vec::new();
                fn collect(shape:&egui::Shape, labels:&mut Vec<String>) {
                    match shape {
                        egui::Shape::Text(t) => labels.push(t.galley.job.text.clone()),
                        egui::Shape::Vec(shapes) => for shape in shapes { collect(shape, labels); },
                        _ => {}
                    }
                }
                for shape in &out.shapes { collect(&shape.shape, &mut labels); }
                assert!(contains(&labels, t!("Microphone mute")));
                assert!(contains(&labels, t!("Leave voice chat")));
                if pending {
                    assert!(!contains(&labels, "Studio"));
                    assert!(!contains(&labels, t!("People in voice chat")));
                    assert!(!contains(&labels, t!("Talking")));
                    assert!(contains(&labels, expected.unwrap()));
                } else {
                    assert!(!contains(&labels, "Studio"), "lease-only cannot display a confirmed room");
                    assert!(!contains(&labels, t!("People in voice chat")));
                    assert!(contains(&labels, t!("Not confirmed")));
                    assert!(contains(&labels, t!("Speakers or headphones")));
                }
                (picked, result)
            };
            let leave = Action::Leave(scope);
            let mute = Action::Mute(scope);
            assert!(frame(leave, false, false).0.is_none());
            assert!(frame(leave, false, false).0.is_none());
            if matches!(step, "submit" | "retry") {
                assert!(matches!(frame(leave, true, true).1, Some(Effect::Requested)));
            } else if pending {
                assert!(frame(leave, true, false).0.is_none());
                assert!(frame(mute, false, false).0.is_none());
                assert_eq!(frame(mute, true, false).0, Some(mute), "fresh one-way Mute remains reachable");
                // Deliberately do not dispatch Mute: fixture expects exactly two Leave submits.
            }
        });
        assert_eq!(visited, ["submit", "queued", "rejected", "retry", "processed", "revoked", "replacement"]);
    }

    #[test]
    fn w53m_parent_qam_people_pointer_cannot_cross_roster_or_return_visit() {
        let (mut state, scope) = party_fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let group = state.chat_groups[&20].clone();
        state.apply(&client.test_publish_voice_roster(scope.session, vec![group.clone()]).unwrap());
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut gestures = Gestures::default();
        let theme = super::super::Theme::default();
        let bounds = Rect::from_min_size(pos2(0., 0.), vec2(500., 880.));
        let row_id = Action::OpenParty(scope).id();
        let mut frame = |state:&State, visit:u64, retire:bool, events:Vec<egui::Event>| {
            if retire { gestures.retire(); } // exact component retirement on resume_after_voice
            let mut picked = None;
            let mut route = None;
            let mut rect = None;
            let mut out = ctx.run_ui(RawInput { screen_rect:Some(bounds), focused:true, events,
                ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let mut rows = DrawerRows {ui, focus:&mut focus, theme:&theme, clip:bounds,
                    span:egui::Rangef::new(24.,470.), y:20., s:1.5, active:true,
                    place:crate::bigpicture::focus::Place::Page,open_style:true};
                picked = paint_live(&mut rows, &mut gestures, Id::new(("w53m-return",visit)),
                    &View::Call(scope), state, &client, 1., true, true, true);
                rect = gestures.shown.iter().find(|r|r.id==row_id).map(|r|r.rect);
                if let Some(action) = picked {
                    route = match action.dispatch(&client,state,ui,1.) {
                        Some(Effect::Review(route)) => Some(route),
                        Some(Effect::Requested) => panic!("People must never send a voice command"),
                        None => None,
                    };
                }
            });
            textures.finish(&mut out);
            (picked,route,rect)
        };
        assert!(frame(&state,1,false,vec![]).0.is_none());
        let point = frame(&state,1,false,vec![]).2.unwrap().center();
        let edge = |pressed| egui::Event::PointerButton { pos:point,
            button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE };
        let down = ||vec![egui::Event::PointerMoved(point),edge(true)];
        let up = ||vec![edge(false)];
        assert!(frame(&state,1,false,down()).0.is_none());
        let old_ticket=client.voice_room_ticket(scope.session,20,31).unwrap();
        let mut changed=group;
        changed.rooms[0].members_in_voice=vec![4];
        let evt=client.test_publish_voice_roster(scope.session,vec![changed]).unwrap();
        state.apply(&evt);
        assert_eq!(client.voice_room_ticket(scope.session,20,31),Some(old_ticket));
        assert_eq!(client.voice_room_member_count(old_ticket,&state.chat_groups[&20].rooms[0]),Some(1));
        // Same coordinates, same lease, a new membership publication. Neither
        // a stale press nor a carried release may become a fresh navigation.
        let released=frame(&state,1,false,up());
        assert_eq!(released.2.unwrap().center(),point);
        assert!(released.0.is_none() && released.1.is_none());
        assert!(frame(&state,1,false,vec![]).0.is_none());
        assert!(frame(&state,1,false,down()).0.is_none());
        let opened=frame(&state,1,false,up());
        assert_eq!(opened.1,Some(VoiceRoute::Group(20)));
        assert!(steam_ui::voice_route_available(&state,opened.1.unwrap()));
        // A QAM visit returning from the full-page route retires the original
        // registration. Keep the synthetic call unchanged across the review.
        assert!(frame(&state,2,true,vec![]).0.is_none());
        assert!(frame(&state,2,false,vec![]).0.is_none());
        assert!(frame(&state,2,false,down()).0.is_none());
        assert!(frame(&state,3,true,up()).0.is_none(),"cross-visit held contact cannot navigate");
        assert!(frame(&state,3,false,vec![]).0.is_none());
        assert!(frame(&state,3,false,down()).0.is_none());
        assert_eq!(frame(&state,3,false,up()).1,Some(VoiceRoute::Group(20)));
        assert!(rx.try_recv().is_err());
    }


    #[test]
    fn m56k_qam_incoming_to_failed_mic_and_replaced_same_peer_safety_rows() {
        use model::voice::{VoiceSettingsReceipt, VoiceSettingsTicket};
        let (mut state, session) = session();
        let peer = model::account_to_steam_id(2);
        state.friends.insert(peer, Relationship::Friend);
        state.personas.insert(peer, model::Persona { steam_id: peer, name: "Synthetic peer".into(), ..Default::default() });
        let invite = VoiceInviteTicket { session, peer, voice_chat: 91, generation: 1 };
        state.voice.incoming_tickets = vec![invite];
        let incoming = View::Incoming(vec![invite]);
        let review = Action::Review(invite);
        assert_eq!(View::current(&state), Some(incoming.clone()));
        let ctx = egui::Context::default();
        let theme = super::super::Theme::default();
        let bounds = Rect::from_min_size(pos2(0., 0.), vec2(500., 880.));
        let mut gestures = Gestures::default();
        let mut textures = FrameTextures::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let owner = Id::unique("m56k-synthetic-visit");
        let mut clock = 0.0f64;
        let mut frame = |state: &State, view: &View, selected: Action, press: bool, feedback: Option<LeaveFeedback>| {
            clock += 0.1;
            let mut picked = None;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true, time: Some(clock),
                ..Default::default() }, |ui| {
                focus.current = Some(selected.id());
                focus.begin(ui, None, press);
                let mut rows = DrawerRows { ui, focus: &mut focus, theme: &theme, clip: bounds,
                    span: egui::Rangef::new(24., 470.), y: 20., s: 1.5, active: true,
                    place: crate::bigpicture::focus::Place::Page, open_style: true };
                picked = if let (View::Call(scope), Some(feedback)) = (view, feedback) {
                    paint_call(&mut rows, &mut gestures, owner, *scope, state,
                        |_, _, _| false, Some(feedback), true, true, true)
                } else {
                    paint(&mut rows, &mut gestures, owner, view, state,
                        |_, _, _| false, clock, true, true, true)
                };
            });
            textures.finish(&mut out);
            let mut labels=Vec::new();
            fn collect(shape: &egui::Shape, labels:&mut Vec<String>) {
                match shape {
                    egui::Shape::Text(t) => labels.push(t.galley.job.text.clone()),
                    egui::Shape::Vec(v) => for shape in v { collect(shape, labels); },
                    _ => {}
                }
            }
            for shape in &out.shapes { collect(&shape.shape,&mut labels); }
            (picked,labels,focus.current)
        };
        let has = |labels: &[String], needle: &str| labels.iter().any(|x| x.to_uppercase().contains(&needle.to_uppercase()));
        assert!(frame(&state,&incoming,review,true,None).0.is_none());
        assert!(frame(&state,&incoming,review,false,None).0.is_none());
        let (picked,labels,_) = frame(&state,&incoming,review,true,None);
        assert_eq!(picked,Some(review));
        assert!(has(&labels,t!("Incoming voice call")));
        assert!(!has(&labels,t!("Leave voice chat")));
        assert!(matches!(review.resolve(&state),Some(Resolved::Review(VoiceRoute::Friends(Some(id)))) if id==peer));

        // Actor now publishes an admitted call to the same peer; the old
        // invitation cannot become a Mute or Leave. No actual answer is sent.
        let scope = VoiceCallScope { session, target: CallTarget::Friend(peer), generation: 12 };
        state.voice.call = Some(Call { target: scope.target, phase: CallPhase::Connecting,
            people: vec![], muted: false, deaf: false, mic_problem: None, speaker_problem: None });
        state.voice_call_scope=Some(scope);
        let view=View::Call(scope);
        let mute=Action::Mute(scope);
        let leave=Action::Leave(scope);
        assert!(review.resolve(&state).is_none());
        assert!(frame(&state,&incoming,review,true,None).0.is_none());
        let (picked,labels,_) = frame(&state,&view,mute,true,None);
        assert!(picked.is_none()); // first actual call presentation
        assert!(has(&labels,t!("Connecting…")));
        assert!(has(&labels,t!("Microphone mute")) && has(&labels,t!("Leave voice chat")));
        state.voice.call.as_mut().unwrap().phase=CallPhase::InCall;
        state.voice.call.as_mut().unwrap().mic_problem=Some("synthetic no input".into());
        state.voice_settings.readback.session=Some(session);
        state.voice_settings.output_volume=1.0;
        state.voice_settings.readback.output_device.verified_route=Some((scope,"synthetic-out".into()));
        let (_,labels,_) = frame(&state,&view,mute,false,None);
        assert!(has(&labels,t!("Microphone unavailable")));
        let (picked,_,focused)=frame(&state,&view,mute,true,None);
        assert_eq!(picked,Some(mute));
        assert_eq!(focused,Some(mute.id()));
        assert!(matches!(mute.resolve(&state),Some(Resolved::Mute(s)) if s==scope));

        state.voice.call.as_mut().unwrap().mic_problem=None;
        let request=VoiceSettingsTicket { session, call:Some(scope), revision:1, request:3 };
        state.voice_settings.readback.input_device.pending=Some((request,Some("synthetic-input".into())));
        let (_,labels,_) = frame(&state,&view,leave,false,None);
        assert!(has(&labels,t!("Pending")));
        state.voice_settings.readback.input_device.pending=None;
        state.voice_settings.readback.input_device.receipt=Some(VoiceSettingsReceipt {
            ticket:request, change:VoiceSettingsChange::Input(Some("synthetic-input".into())),
            outcome:VoiceSettingsOutcome::Unavailable
        });
        let (_,labels,_) = frame(&state,&view,leave,false,None);
        assert!(has(&labels,t!("Device or stream unavailable. Kept the previous setting.")));
        let pending=leave_label(LeaveStatus::ProcessedLocally,0.0,1.0);
        assert!(pending.pending);
        let (picked,labels,focused)=frame(&state,&view,leave,true,Some(pending));
        assert!(picked.is_none());
        assert_eq!(focused,Some(leave.id()),"pending Leave remains a focusable readout");
        assert!(has(&labels,pending.label));
        assert!(frame(&state,&view,mute,false,Some(pending)).0.is_none());
        assert_eq!(frame(&state,&view,mute,true,Some(pending)).0,Some(mute));

        // A later call to the same peer is a distinct generation. Late old
        // input failure and shared leave feedback must not select or block it.
        ctx.data_mut(|d| {
            d.insert_temp(leave_attempt_id(),LeaveAttempt{scope,receipt:None,since:0.0});
            d.insert_temp(shared_leave_attempt_id(),(scope,Option::<LeaveReceipt>::None,0.0f64));
        });
        let next=VoiceCallScope { generation:scope.generation+1,..scope };
        state.voice_call_scope=Some(next);
        state.voice.call.as_mut().unwrap().phase=CallPhase::InCall;
        state.voice_settings.readback.output_device.verified_route=Some((next,"synthetic-out".into()));
        let next_view=View::Call(next);
        assert!(mute.resolve(&state).is_none() && leave.resolve(&state).is_none());
        assert!(frame(&state,&view,leave,true,None).0.is_none());
        let next_leave=Action::Leave(next);
        let (picked,labels,_) = frame(&state,&next_view,next_leave,true,None);
        assert!(picked.is_none(),"new same-peer call needs a new presented input");
        assert!(!has(&labels,t!("Device or stream unavailable. Kept the previous setting.")));
        assert!(!has(&labels,t!("Voice request rejected. Check the current session and retry.")));
        assert!(frame(&state,&next_view,next_leave,false,None).0.is_none());
        let (picked,_,focused)=frame(&state,&next_view,next_leave,true,None);
        assert_eq!(picked,Some(next_leave));
        assert_eq!(focused,Some(next_leave.id()));
        assert!(matches!(next_leave.resolve(&state),Some(Resolved::Leave(s)) if s==next));
        assert!(ctx.data(|d|d.get_temp::<LeaveAttempt>(leave_attempt_id())).is_none());
        assert!(ctx.data(|d|d.get_temp::<(VoiceCallScope,Option<LeaveReceipt>,f64)>(shared_leave_attempt_id())).is_none());
    }

}
