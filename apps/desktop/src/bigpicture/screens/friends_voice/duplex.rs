//! Shared friend/group live-capture duplex controls. No device operation is
//! issued by observing, painting or expiring a readback.
use super::*;
use model::voice::{VoiceDuplexReadback, VoiceDuplexScope};
use std::time::{Duration, Instant, SystemTime};

// Independent of the sample clocks: an outstanding edit belongs to the
// exact, still-admitted input, not to a particular meter frame. An output
// switch is not an input revocation. No operation is issued here.
fn current_capture(state: &State, scope: VoiceDuplexScope) -> bool {
    let rb = &state.voice_settings.readback;
    scope.stream != 0 && rb.duplex_stream == scope.stream
        && rb.capture == Some((scope.call, scope.capture))
        && rb.duplex.is_none_or(|r| r.scope == scope)
        && microphone_permission_current(state, scope.call)
        && activity_route_current(state, scope.call, true)
}

fn observed_at(state: &State, now: Instant, wall: SystemTime) -> Option<VoiceDuplexReadback> {
    let read = state.voice_settings.readback.duplex?;
    (current_capture(state, read.scope) && read.fresh_at(now, wall)).then_some(read)
}

fn selected(read: VoiceDuplexReadback, echo: bool) -> bool {
    if echo { read.echo_selected } else { read.noise_selected }
}

fn applied(read: VoiceDuplexReadback, echo: bool) -> bool {
    selected(read, echo) && if echo { read.echo_applied } else { read.noise_applied }
}

fn change_allowed_at(state: &State, echo: bool, enabled: bool, scope: VoiceDuplexScope,
    now: Instant, wall: SystemTime) -> bool {
    observed_at(state, now, wall).is_some_and(|r| r.scope == scope && selected(r, echo) != enabled
        && (!echo || !call_device_change_pending(state, scope.call, false)))
}

pub(super) fn change_allowed(state: &State, echo: bool, enabled: bool, scope: VoiceDuplexScope) -> bool {
    change_allowed_at(state, echo, enabled, scope, Instant::now(), SystemTime::now())
}

pub(super) fn change(state: &State, echo: bool, original: bool, scope: VoiceDuplexScope) -> Option<VoiceSettingsChange> {
    if !change_allowed(state, echo, !original, scope) { return None; }
    Some(if echo {
        VoiceSettingsChange::EchoCancellation { enabled: !original, scope }
    } else {
        VoiceSettingsChange::NoiseSuppression { enabled: !original, scope }
    })
}

pub(super) fn is_change(change: &VoiceSettingsChange) -> bool {
    matches!(change, VoiceSettingsChange::NoiseSuppression { .. } | VoiceSettingsChange::EchoCancellation { .. })
}

pub(super) fn outcome_label(outcome: &VoiceSettingsOutcome) -> Option<&'static str> {
    match outcome {
        VoiceSettingsOutcome::Unavailable => Some(t!("Voice processing unavailable.")),
        VoiceSettingsOutcome::SelectedForCapture => None, // row is the actual readback
        _ => settings_outcome_label(outcome),
    }
}

#[derive(Clone, Copy)]
struct PendingEdit {
    view: View,
    visit: u64,
    ticket: VoiceSettingsTicket,
    scope: VoiceDuplexScope,
    since: f64,
}

pub(super) fn note_request(ctx: &egui::Context, view: View, visit: u64, ticket: VoiceSettingsTicket,
    change: &VoiceSettingsChange, now: f64) {
    let scope = match change {
        VoiceSettingsChange::NoiseSuppression { scope, .. } |
        VoiceSettingsChange::EchoCancellation { scope, .. } => *scope,
        _ => return,
    };
    ctx.data_mut(|d| d.insert_temp(voice_id("duplex-request"),
        PendingEdit { view, visit, ticket, scope, since: now }));
}

fn pending_feedback(ctx: &egui::Context, view: View, visit: u64, state: &State,
    now: f64) -> (Option<&'static str>, bool) {
    let key = voice_id("duplex-request");
    let Some(p) = ctx.data(|d| d.get_temp::<PendingEdit>(key))
        else { return (None, false); };
    if p.view != view || p.visit != visit || session_scope(state) != Some(p.ticket.session)
        || call_scope(state) != p.ticket.call
        || state.voice_settings.readback.receipt.as_ref().is_some_and(|r| r.ticket == p.ticket)
    {
        ctx.data_mut(|d| d.remove::<PendingEdit>(key));
        return (None, false);
    }
    if !current_capture(state, p.scope) {
        // Retire on actual revocation/replacement, never on sample age.
        ctx.data_mut(|d| d.remove::<PendingEdit>(key));
        return (Some(t!("Voice settings changed. Review and try again.")), false);
    }
    let label = request_label(now, p.since);
    let waiting = label != t!("Not confirmed");
    if waiting { ctx.request_repaint_after(Duration::from_millis(100)); }
    (Some(label), waiting)
}

fn reference_current(state: &State, read: VoiceDuplexReadback) -> bool {
    // A group does not get an implied presentation reference. Only the same
    // admitted call's output proof is a witness, independent of capture.
    call_playback_readout(state, read.scope.call) == Some(CallPlaybackReadout::Ready)
}

fn detail(read: VoiceDuplexReadback, echo: bool, reference_current: bool) -> Option<&'static str> {
    if !selected(read, echo) { return None; }
    if applied(read, echo) && (!echo || reference_current) { return Some(t!("Active")); }
    Some(if echo { t!("Waiting for echo processing") } else { t!("Waiting for noise processing") })
}

pub(super) fn rows(bp: &mut BigPicture, ui: &mut Ui, panel: &mut Panel,
    controls: &mut Controls, state: &State, base: Option<SettingsBaseline>, enabled: bool, now: f64) {
    rows_at(bp, ui, panel, controls, state, base, enabled, now, (Instant::now(), SystemTime::now()));
}

fn rows_at(bp: &mut BigPicture, ui: &mut Ui, panel: &mut Panel,
    controls: &mut Controls, state: &State, base: Option<SettingsBaseline>, enabled: bool, now: f64,
    clocks: (Instant, SystemTime)) {
    let read = observed_at(state, clocks.0, clocks.1);
    let (feedback, waiting) = pending_feedback(ui.ctx(), controls.view, controls.visit, state, now);
    if let Some(message) = feedback { panel.text(ui, message, false); }
    if read.is_some() {
        // Bound the visible lifetime even if the actor stalls, suspends or
        // never publishes another settings event. This only repaints the pane.
        ui.ctx().request_repaint_after(Duration::from_millis(60));
    }
    let input_ready = enabled && !waiting && !controls.ptt_transition && controls.requests.device_ready(true)
        && !controls.block_panel && !panel.input_blocked
        && ui.is_enabled();
    let live = endpoint_scope(state, controls.view);
    let reference_current = read.is_some_and(|read| reference_current(state, read));
    for (echo, title) in [(false, t!("Noise suppression")), (true, t!("Echo cancellation"))] {
        let id = if let Some(scope) = live {
            voice_id((scope, controls.visit, "duplex", echo))
        } else {
            voice_id((controls.session, controls.visit, "duplex", echo))
        };
        let Some(read) = read else {
            // No recent proof: don't paint an invented Off or an enabled
            // switch that could open the microphone just to configure it.
            if live.is_some() {
                panel.card_with_readout_focus(bp, ui, id, title,
                    Some(t!("Requires active microphone")), Some(t!("Unavailable")), false, false, true);
            } else {
                panel.row(bp, ui, id, title, Some(t!("Requires active microphone")),
                    Some(t!("Unavailable")), false, false);
            }
            continue;
        };
        // Stable height independent of sampled Active/Waiting/Off, so
        // volatile audio flags cannot move the pointer's activation target.
        let rect = Rect::from_min_size(pos2(panel.left, panel.y), vec2(panel.width,
            (74.0 * panel.scale).max(paint::MIN_HIT_TARGET_PX)));
        panel.y += rect.height() + 5.0 * panel.scale;
        let value = selected(read, echo);
        let press = base.filter(|b| b.call == Some(read.scope.call))
            .map(|b| b.press(SettingsEdit::Duplex { echo, original: value, scope: read.scope }));
        let direction_ready = !echo || (controls.requests.device_ready(false)
            && !call_device_change_pending(state, read.scope.call, false));
        let usable = input_ready && direction_ready && press.is_some();
        let subtitle = detail(read, echo, reference_current);
        if usable {
            let hit = sp_row_toggle(ui, &mut bp.focus, id, rect, panel.clip, title, subtitle, value, panel.scale);
            if let Some(press) = panel.guard_hit(bp, ui, id, VoicePaint {
                rect: action_hit_rect(rect), clip: panel.clip, review: None,
            }, hit, press.as_ref()).and_then(VoiceActivation::settings) {
                controls.choose(Intent::Settings(press));
            }
        } else {
            if live.is_some() {
                keep_voice_readout_focus(&mut bp.focus, ui, id, action_hit_rect(rect), panel.clip);
            }
            let mut disabled = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            disabled.disable();
            let mut inert = Focus::default();
            let _ = sp_row_toggle(&disabled, &mut inert, id, rect, panel.clip, title, subtitle, value, panel.scale);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> VoiceDuplexReadback {
        VoiceDuplexReadback {
            scope: VoiceDuplexScope { call: VoiceCallScope {
                session: VoiceSessionScope { account: 1, epoch: 2 }, target: CallTarget::Friend(3),
                generation: 4,
            }, capture: 5, stream: 6 },
            noise_selected: true, echo_selected: true, noise_applied: true, echo_applied: false,
            sampled_at: Instant::now(), sampled_wall: SystemTime::now(),
        }
    }

    fn friend_fixture(r: VoiceDuplexReadback) -> State {
        let call = r.scope.call;
        let mut s = State::default();
        s.phase = client::state::Phase::LoggedIn;
        s.steam_id = call.session.account;
        s.account = "fixture".into();
        s.voice_session_scope = Some(call.session);
        s.voice_call_scope = Some(call);
        s.friends.insert(3, Relationship::Friend);
        s.voice.call = Some(Call { target: call.target, phase: CallPhase::InCall, muted: false, deaf: false,
            people: vec![], mic_problem: None, speaker_problem: None });
        s.voice_settings.readback.session = Some(call.session);
        s.voice_settings.readback.capture = Some((call,r.scope.capture));
        s.voice_settings.readback.duplex_stream = r.scope.stream;
        s.voice_settings.readback.duplex = Some(r);
        s.voice_settings.readback.input_device.verified_route = Some((call,"fixture-mic".into()));
        s
    }

    #[test]
    fn m42b_direct_duplex_same_caption_replacement_never_borrows_old_graph_or_receipt() {
        let read = sample();
        let call = read.scope.call;
        let mut state = friend_fixture(read);
        state.link = client::Link::Online;
        state.voice_settings.input = Some("mic".into());
        state.voice_settings.output = Some("out".into());
        state.voice_settings.output_volume = 1.0;
        state.voice_settings.readback.inventory_revision = Some(3);
        state.voice_settings.readback.input_device.verified_route = Some((call, "mic".into()));
        state.voice_settings.readback.output_device.verified_route = Some((call, "out".into()));
        let endpoint = |id: &str| AudioDevice { id: id.into(), name: "USB headset".into() };
        let inventory = |s: &mut State, ins: &[&str], outs: &[&str]| {
            s.apply(&client::Event::Voice(model::voice::VoiceEvent::Devices {
                inputs: ins.iter().map(|id| endpoint(id)).collect(),
                outputs: outs.iter().map(|id| endpoint(id)).collect(),
            }));
        };
        let visible = |s: &State| observed_at(s, read.sampled_at, read.sampled_wall).is_some();
        inventory(&mut state, &["mic"], &["out"]);
        assert!(visible(&state) && reference_current(&state, read));
        inventory(&mut state, &["mic"], &["new-out"]);
        assert!(visible(&state));
        assert!(!reference_current(&state, read));
        inventory(&mut state, &["new-mic"], &["new-out"]);
        let mut old = state.voice_settings.clone();
        old.readback.input_device.receipt = Some(model::voice::VoiceSettingsReceipt {
            ticket: VoiceSettingsTicket { session: call.session, call: Some(call), revision: 1, request: 1 },
            change: VoiceSettingsChange::Input(Some("mic".into())), outcome: VoiceSettingsOutcome::Preference,
        });
        state.apply(&client::Event::Voice(model::voice::VoiceEvent::Settings(old)));
        assert!(!visible(&state) && !reference_current(&state, read));
        assert!(!change_allowed_at(&state, false, false, read.scope, read.sampled_at, read.sampled_wall));
        // Explicit replacement is selectable; neither selection nor its receipt is active graph proof.
        state.voice_settings.input = Some("new-mic".into());
        assert!(!visible(&state));
        state.voice_settings.readback.input_device.verified_route = Some((call, "new-mic".into()));
        let fresh = VoiceDuplexReadback { scope: VoiceDuplexScope { stream: read.scope.stream + 1, ..read.scope }, ..read };
        state.voice_settings.readback.duplex_stream = fresh.scope.stream;
        state.voice_settings.readback.duplex = Some(fresh);
        assert!(visible(&state));
        assert!(!change_allowed_at(&state, false, false, read.scope, read.sampled_at, read.sampled_wall));
        state.voice_settings.output = None;
        state.voice_settings.readback.output_device.verified_route = None;
        assert!(!reference_current(&state, fresh), "default and an input grant cannot prove playback");
        state.voice_settings.readback.output_device.verified_route = Some((call, "new-out".into()));
        assert!(reference_current(&state, fresh));
    }

    #[test]
    fn w52_duplex_ui_press_uses_only_same_current_capture_and_route() {
        let r = sample();
        let call = r.scope.call;
        let mut s = friend_fixture(r);
        let allowed = |s: &State, scope| change_allowed_at(s, true, false, scope, r.sampled_at, r.sampled_wall);
        assert!(allowed(&s, r.scope));
        assert!(!change_allowed_at(&s, true, true, r.scope, r.sampled_at, r.sampled_wall));
        assert!(!allowed(&s, VoiceDuplexScope { stream: r.scope.stream + 1, ..r.scope }));
        s.voice_settings.readback.input_device.verified_route = None;
        assert!(!allowed(&s, r.scope));
        s.voice_settings.readback.input_device.verified_route = Some((call,"fixture-mic".into()));
        s.voice.call.as_mut().unwrap().muted = true;
        assert!(!allowed(&s, r.scope));
        s.voice.call.as_mut().unwrap().muted = false;
        let newer = VoiceDuplexScope { stream: r.scope.stream + 1, ..r.scope };
        s.voice_settings.readback.duplex_stream = newer.stream;
        s.voice_settings.readback.duplex = Some(VoiceDuplexReadback { scope: newer, ..r });
        assert!(!allowed(&s, r.scope) && allowed(&s, newer));
        s.voice_session_scope = Some(VoiceSessionScope { epoch: 99, ..call.session });
        assert!(!allowed(&s, newer));
    }

    #[test]
    fn m24k_room_duplex_echo_reference_is_independent_of_the_group_input() {
        let sample=sample();
        let call=VoiceCallScope{target:CallTarget::Room{group:11,room:12},..sample.scope.call};
        let read=VoiceDuplexReadback{scope:VoiceDuplexScope{call,..sample.scope},echo_applied:true,..sample};
        let mut state=State::default();
        state.phase=client::state::Phase::LoggedIn;
        state.link=client::Link::Online;
        state.steam_id=call.session.account;
        state.account="synthetic".into();
        state.chat_groups.insert(11,model::ChatGroup{id:11,rooms:vec![model::ChatRoomChannel{
            id:12,voice_allowed:true,..Default::default()}],..Default::default()});
        state.voice_session_scope=Some(call.session);
        state.voice_call_scope=Some(call);
        state.voice.call=Some(Call{target:call.target,phase:CallPhase::InCall,muted:false,deaf:false,
            people:vec![],mic_problem:None,speaker_problem:None});
        state.voice_settings.input=Some("mic".into());
        state.voice_settings.output_volume=1.0;
        state.voice_settings.readback.session=Some(call.session);
        state.voice_settings.readback.capture=Some((call,read.scope.capture));
        state.voice_settings.readback.duplex_stream=read.scope.stream;
        state.voice_settings.readback.duplex=Some(read);
        state.voice_settings.readback.input_device.verified_route=Some((call,"mic".into()));
        state.voice_settings.readback.output_device.verified_route=Some((call,"speaker".into()));
        let seen=|s:&State|observed_at(s,read.sampled_at,read.sampled_wall);
        assert!(seen(&state).is_some() && reference_current(&state,read));
        assert_eq!(detail(read,true,reference_current(&state,read)),Some(t!("Active")));
        state.voice.call.as_mut().unwrap().speaker_problem=Some("synthetic failure".into());
        assert!(seen(&state).is_some(), "capture proof is independent of speaker failure");
        assert!(!reference_current(&state,read));
        assert_eq!(detail(read,false,false),Some(t!("Active")));
        assert_eq!(detail(read,true,false),Some(t!("Waiting for echo processing")));
        state.voice.call.as_mut().unwrap().speaker_problem=None;
        state.voice_settings.input=Some("replacement".into());
        assert!(seen(&state).is_none(),"group cannot use an old selected input's report");
        state.voice_settings.input=Some("mic".into());
        state.voice.call.as_mut().unwrap().mic_problem=Some("synthetic input failure".into());
        assert!(seen(&state).is_none());
    }

    #[test]
    fn w53_duplex_output_switch_pending_keeps_noise_active_and_demotes_echo_only() {
        for target in [CallTarget::Friend(3), CallTarget::Room { group: 11, room: 12 }] {
            let base = sample();
            let call = VoiceCallScope { target, ..base.scope.call };
            let read = VoiceDuplexReadback { scope: VoiceDuplexScope { call, ..base.scope }, echo_applied: true, ..base };
            let mut state = State::default();
            state.phase = client::state::Phase::LoggedIn;
            state.link = client::Link::Online;
            state.steam_id = call.session.account;
            state.account = "synthetic".into();
            state.friends.insert(3, Relationship::Friend);
            state.chat_groups.insert(11, model::ChatGroup { id: 11, rooms: vec![model::ChatRoomChannel {
                id: 12, voice_allowed: true, ..Default::default() }], ..Default::default() });
            state.voice_session_scope = Some(call.session);
            state.voice_call_scope = Some(call);
            state.voice.call = Some(Call { target, phase: CallPhase::InCall, muted: false, deaf: false,
                people: vec![], mic_problem: None, speaker_problem: None });
            state.voice_settings.input = Some("mic".into());
            state.voice_settings.output = Some("old-speaker".into());
            state.voice_settings.output_volume = 1.0;
            let rb = &mut state.voice_settings.readback;
            rb.session = Some(call.session);
            rb.capture = Some((call, read.scope.capture));
            rb.duplex_stream = read.scope.stream;
            rb.duplex = Some(read);
            rb.input_device.verified_route = Some((call, "mic".into()));
            rb.output_device.verified_route = Some((call, "old-speaker".into()));
            let seen = |s: &State| observed_at(s, read.sampled_at, read.sampled_wall);
            assert!(reference_current(&state, seen(&state).unwrap()));
            let ticket = VoiceSettingsTicket { session: call.session, call: Some(call), revision: 1, request: 1 };
            state.voice_settings.readback.output_device.pending = Some((ticket, Some("new-speaker".into())));
            assert_eq!(call_playback_readout(&state, call), Some(CallPlaybackReadout::Pending));
            let current = seen(&state).expect("output pending retains active input readback");
            assert!(current.noise_selected && current.echo_selected);
            assert_eq!(detail(current, false, reference_current(&state, current)), Some(t!("Active")));
            assert_eq!(detail(current, true, reference_current(&state, current)), Some(t!("Waiting for echo processing")));
            assert!(change_allowed_at(&state, false, false, read.scope, read.sampled_at, read.sampled_wall));
            assert!(!change_allowed_at(&state, true, false, read.scope, read.sampled_at, read.sampled_wall));

            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let view = match target { CallTarget::Friend(id) => View::Friend(Some(id)),
                CallTarget::Room { group, .. } => View::Group(group) };
            let change = VoiceSettingsChange::NoiseSuppression { enabled: false, scope: read.scope };
            let request = VoiceSettingsTicket { request: 2, ..ticket };
            note_request(&ctx, view, 7, request, &change, 1.0);
            let mut feedback = (None, false);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                feedback = pending_feedback(ui.ctx(), view, 7, &state, 1.1);
            });
            textures.finish(&mut output);
            assert_eq!(feedback, (Some(t!("Waiting for confirmation")), true));
            // Input pending is still a hard seal; the original feedback retires on next frame.
            state.voice_settings.readback.input_device.pending = Some((VoiceSettingsTicket { request: 3, ..ticket }, None));
            assert!(seen(&state).is_none());
            assert!(!change_allowed_at(&state, false, false, read.scope, read.sampled_at, read.sampled_wall));
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let next = pending_feedback(ui.ctx(), view, 7, &state, 1.2);
                if next.0.is_some() { feedback = next; }
            });
            textures.finish(&mut output);
            assert_eq!(feedback, (Some(t!("Voice settings changed. Review and try again.")), false));
        }
    }

    #[test]
    fn m43a_group_duplex_inventory_contradiction_does_not_borrow_late_same_name_proof() {
        let old = sample();
        let call = VoiceCallScope {
            target: CallTarget::Room { group: 11, room: 12 },
            ..old.scope.call
        };
        let read = VoiceDuplexReadback {
            scope: VoiceDuplexScope { call, ..old.scope },
            echo_applied: true,
            ..old
        };
        let mut state = friend_fixture(read);
        state.link = client::Link::Online;
        state.chat_groups.insert(11, model::ChatGroup {
            id: 11,
            rooms: vec![model::ChatRoomChannel {
                id: 12, voice_allowed: true, ..Default::default()
            }],
            ..Default::default()
        });
        state.voice_settings.input = Some("old-mic".into());
        state.voice_settings.output = Some("old-speaker".into());
        state.voice_settings.output_volume = 1.0;
        let rb = &mut state.voice_settings.readback;
        rb.inventory_revision = Some(3);
        rb.input_device.verified_route = Some((call, "old-mic".into()));
        rb.output_device.verified_route = Some((call, "old-speaker".into()));
        let old_settings = state.voice_settings.clone();
        let publish_settings = |s: &mut State, settings| {
            s.apply(&client::Event::Voice(model::voice::VoiceEvent::Settings(settings)));
        };
        let publish_devices = |s: &mut State, ins: &[&str], outs: &[&str]| {
            let named = |id: &str| AudioDevice { id: id.into(), name: "Same USB headset".into() };
            s.apply(&client::Event::Voice(model::voice::VoiceEvent::Devices {
                inputs: ins.iter().map(|id| named(id)).collect(),
                outputs: outs.iter().map(|id| named(id)).collect(),
            }));
        };
        let observe = |s: &State, elapsed| observed_at(s,
            read.sampled_at + elapsed, read.sampled_wall + elapsed);
        let now = Duration::from_millis(25);
        publish_devices(&mut state, &["old-mic"], &["old-speaker"]);
        publish_settings(&mut state, old_settings.clone());
        let stable = observe(&state, now).expect("same call and exact same devices");
        assert_eq!(detail(stable, true, reference_current(&state, stable)), Some(t!("Active")));

        for outputs in [&["new-speaker"][..], &["old-speaker", "old-speaker"][..]] {
            publish_devices(&mut state, &["old-mic"], outputs);
            // A late settings event can still carry the original graph proof.
            publish_settings(&mut state, old_settings.clone());
            let output_lost = observe(&state, now).expect("speaker loss does not revoke capture");
            assert_eq!(detail(output_lost, false, false), Some(t!("Active")));
            assert_eq!(detail(output_lost, true, reference_current(&state, output_lost)),
                Some(t!("Waiting for echo processing")));
        }

        publish_devices(&mut state, &["new-mic"], &["new-speaker"]);
        publish_settings(&mut state, old_settings.clone());
        assert!(observe(&state, now).is_none(), "same caption is not the old input identity");
        assert!(!change_allowed_at(&state, false, false, read.scope,
            read.sampled_at + now, read.sampled_wall + now));

        let mut fresh_settings = old_settings.clone();
        fresh_settings.input = Some("new-mic".into());
        fresh_settings.output = Some("new-speaker".into());
        let fresh = VoiceDuplexReadback {
            scope: VoiceDuplexScope { stream: read.scope.stream + 1, ..read.scope },
            echo_applied: false,
            sampled_at: read.sampled_at + Duration::from_millis(10),
            sampled_wall: read.sampled_wall + Duration::from_millis(10),
            ..read
        };
        let rb = &mut fresh_settings.readback;
        rb.inventory_revision = Some(4);
        rb.input_device.verified_route = Some((call, "new-mic".into()));
        rb.output_device.verified_route = Some((call, "new-speaker".into()));
        rb.duplex_stream = fresh.scope.stream;
        rb.duplex = Some(fresh);
        publish_settings(&mut state, fresh_settings.clone());
        let current = observe(&state, now).expect("new current input is usable");
        assert_eq!(current.scope, fresh.scope);
        assert_eq!(detail(current, true, reference_current(&state, current)),
            Some(t!("Waiting for echo processing")));
        fresh_settings.readback.duplex = Some(VoiceDuplexReadback {
            echo_applied: true,
            sampled_at: fresh.sampled_at + Duration::from_millis(1),
            sampled_wall: fresh.sampled_wall + Duration::from_millis(1),
            ..fresh
        });
        publish_settings(&mut state, fresh_settings.clone());
        let verified = observe(&state, now).expect("active graph with fresh applied receipt");
        assert_eq!(detail(verified, true, reference_current(&state, verified)), Some(t!("Active")));
        publish_settings(&mut state, old_settings);
        assert!(observe(&state, now).is_none(), "late settings cannot pair new proof with retired input");
        publish_settings(&mut state, fresh_settings);
        assert!(observe(&state, now).is_some(), "current published graph restores readback");
    }

    #[test]
    fn w53_group_duplex_fault_and_output_switch_keep_read_only_focus() {
        let sample = sample();
        let call = VoiceCallScope { target: CallTarget::Room { group: 11, room: 12 }, ..sample.scope.call };
        let read = VoiceDuplexReadback { scope: VoiceDuplexScope { call, ..sample.scope }, ..sample };
        let mut state = friend_fixture(read);
        state.link = client::Link::Online;
        state.chat_groups.insert(11, model::ChatGroup { id: 11,
            rooms: vec![model::ChatRoomChannel { id: 12, voice_allowed: true, ..Default::default() }],
            ..Default::default() });
        state.voice_settings.output_volume = 1.0;
        state.voice_settings.readback.output_device.verified_route = Some((call, "fixture-speaker".into()));
        let ticket = VoiceSettingsTicket { session: call.session, call: Some(call), revision: 1, request: 2 };
        let view = View::Group(11);
        let visit = 7;
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let lease = VoiceRoomTicket { session: call.session, group: 11, room: 12, lease: 1 };
        let mut paint_rows = |state: &State, echo: bool| {
            let row = voice_id((call, visit, "duplex", echo));
            let mut observed = (false, false, false, 0);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                bp.focus.current = Some(row);
                bp.focus.begin(ui, None, true);
                let frame = ui.ctx().cumulative_frame_nr();
                let surface = VoiceSurface { view, visit, session: Some(call.session), call: Some(call),
                    call_presentation: Some((CallPhase::InCall, false)), room_lease: Some(lease), review: None };
                let mut panel = Panel { reader_offer: None, left: 10.0, width: 430.0, y: 20.0, scale: 1.42,
                    input_blocked: false, clip, gate: VoiceGate::new(None, surface, frame, true, false),
                    touch_scroll: false, scroll_key: String::new(), member_manual_scroll: false,
                    member_scroll_in_flight: false, group_member_focus: None };
                let mut controls = Controls { view, session: Some(call.session), room_lease: Some(lease), visit, frame,
                    key: Id::NULL, pending: None, device_picker: None, requests: VoiceRequests::default(),
                    ptt_transition: false, block_panel: false, intent: None, enabled: true };
                rows_at(&mut bp, ui, &mut panel, &mut controls, state, SettingsBaseline::observed(state),
                    true, 1.0, (read.sampled_at, read.sampled_wall));
                observed = (bp.focus.current == Some(row) && bp.focus.focused().is_some(),
                    controls.intent.is_none(), !panel.gate.next.rows.contains_key(&row),
                    panel.gate.next.rows.values().filter(|row| row.settings.is_some()).count());
            });
            textures.finish(&mut output);
            let labels = output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.clone()), _ => None,
            }).collect::<Vec<_>>();
            (observed, labels)
        };

        state.voice.call.as_mut().unwrap().mic_problem = Some("synthetic microphone loss".into());
        for echo in [false, true] {
            let (observed, labels) = paint_rows(&state, echo);
            assert_eq!(observed, (true, true, true, 0));
            for label in [t!("Requires active microphone"), t!("Unavailable")] {
                assert!(labels.iter().any(|painted| painted == label));
            }
        }
        state.voice.call.as_mut().unwrap().mic_problem = None;
        state.voice_settings.readback.output_device.pending = Some((ticket, Some("replacement".into())));
        let (observed, _) = paint_rows(&state, true);
        // Echo remains passive; Noise keeps its real settings operation.
        assert_eq!(observed, (true, true, true, 1));
    }

    #[test]
    fn w53_duplex_same_stream_stale_sample_keeps_pending_ticket() {
        let r = sample();
        let call = r.scope.call;
        let view = View::Friend(Some(3));
        let visit = 7;
        let ticket = VoiceSettingsTicket { session: call.session, call: Some(call), revision: 1, request: 1 };
        let change = VoiceSettingsChange::NoiseSuppression { enabled: false, scope: r.scope };
        let mut state = friend_fixture(r);
        state.link = client::Link::Online;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 900.0));
        let stored = || ctx.data(|d| d.get_temp::<PendingEdit>(voice_id("duplex-request")))
            .map(|p| (p.ticket, p.since));
        // Paint the actual rows with deterministic monotonic/wall clocks.
        // Count registered settings operations, not navigable read-only cards.
        let mut render = |state: &State, now: f64, mono: u64, wall: u64| {
            let mut actions = 0;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, true);
                let frame = ui.ctx().cumulative_frame_nr();
                let surface = VoiceSurface { view, visit, session: Some(call.session), call: Some(call),
                    call_presentation: Some((CallPhase::InCall, false)), room_lease: None, review: None };
                let mut panel = Panel { reader_offer: None, left: 10.0, width: 520.0, y: 20.0, scale: 1.0,
                    input_blocked: false, clip, gate: VoiceGate::new(None, surface, frame, true, false),
                    touch_scroll: false, scroll_key: String::new(), member_manual_scroll: false,
                    member_scroll_in_flight: false, group_member_focus: None };
                let mut controls = Controls { view, session: Some(call.session), room_lease: None, frame, visit,
                    key: Id::NULL, pending: None, device_picker: None, requests: VoiceRequests::default(),
                    ptt_transition: false, block_panel: false, intent: None, enabled: true };
                rows_at(&mut bp, ui, &mut panel, &mut controls, state, SettingsBaseline::observed(state),
                    true, now, (r.sampled_at + Duration::from_millis(mono), r.sampled_wall + Duration::from_millis(wall)));
                actions = panel.gate.next.rows.values().filter(|row| row.settings.is_some()).count();
                assert!(controls.intent.is_none(), "observing a sample or receipt must not re-send a request");
            });
            textures.finish(&mut output);
            let labels: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.clone()), _ => None,
            }).collect();
            (actions, labels)
        };
        let has = |labels: &[String], label: &str| labels.iter().any(|l| l == label);
        let (actions, _) = render(&state, 1.0, 0, 0);
        assert_eq!(actions, 2);
        note_request(&ctx, view, visit, ticket, &change, 1.0);
        for (mono, wall) in [(120, 120), (60, 85)] {
            let (actions, labels) = render(&state, 1.15, mono, wall);
            assert_eq!(actions, 0);
            assert!(has(&labels, t!("Waiting for confirmation")) && has(&labels, t!("Unavailable")));
            assert!(!has(&labels, t!("Active")) && !has(&labels, t!("Voice settings changed. Review and try again.")));
            assert_eq!(stored(), Some((ticket, 1.0)));
        }
        let fresh = VoiceDuplexReadback { sampled_at: r.sampled_at + Duration::from_millis(160),
            sampled_wall: r.sampled_wall + Duration::from_millis(160), ..r };
        state.voice_settings.readback.duplex = None;
        assert_eq!(render(&state, 1.16, 160, 160).0, 0);
        assert_eq!(stored(), Some((ticket, 1.0)));
        state.voice_settings.readback.duplex = Some(fresh);
        let unrelated = VoiceSettingsTicket { request: 2, ..ticket };
        let receipt = |ticket| model::voice::VoiceSettingsReceipt {
            ticket, change: change.clone(), outcome: VoiceSettingsOutcome::SelectedForCapture,
        };
        state.voice_settings.readback.receipt = Some(receipt(unrelated));
        let (actions, labels) = render(&state, 1.17, 170, 170);
        assert_eq!(actions, 0, "same-generation recovery still owns the outstanding request");
        assert!(has(&labels, t!("Active")) && has(&labels, t!("Waiting for confirmation")));
        assert_eq!(stored(), Some((ticket, 1.0)));
        // Quiet frames cannot move the original deadline. Even a stale
        // sample never enables an action on expiry.
        let deadline = 1.0 + REQUEST_UNCONFIRMED_SECONDS;
        let (actions, labels) = render(&state, deadline, 400, 400);
        assert_eq!(actions, 0);
        assert!(has(&labels, t!("Not confirmed")) && !has(&labels, t!("Active")));
        state.voice_settings.readback.receipt = Some(receipt(ticket));
        let (_, labels) = render(&state, deadline + 0.1, 400, 400);
        assert_eq!(stored(), None);
        assert!(!has(&labels, t!("Not confirmed")) && !has(&labels, t!("Waiting for confirmation")));

        note_request(&ctx, view, visit, unrelated, &change, deadline + 0.2);
        let (_, labels) = render(&state, deadline + 0.3, 400, 400);
        assert!(has(&labels, t!("Waiting for confirmation")), "late old receipt cannot retire a later gesture");
        assert_eq!(stored(), Some((unrelated, deadline + 0.2)));
    }

    #[test]
    fn w53_duplex_pending_scope_boundaries_still_retire() {
        let r = sample();
        let call = r.scope.call;
        let ticket = VoiceSettingsTicket { session: call.session, call: Some(call), revision: 1, request: 2 };
        let change = VoiceSettingsChange::NoiseSuppression { enabled: false, scope: r.scope };
        let view = View::Friend(Some(3));
        for boundary in 0..7 {
            let mut state = friend_fixture(r);
            let ctx = egui::Context::default();
            note_request(&ctx, view, 7, ticket, &change, 1.0);
            let mut visible = view;
            let mut visit = 7;
            match boundary {
                0 => visible = View::Group(11),
                1 => visit = 8,
                2 => state.voice_session_scope = None,
                3 => state.voice_call_scope = None,
                4 => state.voice_settings.readback.capture = Some((call, r.scope.capture + 1)),
                5 => state.voice_settings.readback.duplex_stream += 1,
                _ => state.voice.call.as_mut().unwrap().muted = true,
            }
            let feedback = pending_feedback(&ctx, visible, visit, &state, 1.2);
            let expected = (boundary >= 4).then_some(t!("Voice settings changed. Review and try again."));
            assert_eq!(feedback, (expected, false), "boundary {boundary}");
            assert_eq!(pending_feedback(&ctx, visible, visit, &state, 1.3), (None, false));
            assert!(ctx.data(|d| d.get_temp::<PendingEdit>(voice_id("duplex-request"))).is_none());
        }
    }

    #[test]
    fn w52_duplex_rows_do_not_describe_selected_echo_as_applied_without_reference() {
        let r = sample();
        assert!(selected(r, true) && !applied(r, true));
        assert!(applied(r, false));
        assert_eq!(detail(r, true, true), Some(t!("Waiting for echo processing")));
        assert_eq!(detail(r, false, false), Some(t!("Active")));
        let echo = VoiceDuplexReadback { echo_applied: true, ..r };
        assert_eq!(detail(echo, true, false), Some(t!("Waiting for echo processing")));
        assert_eq!(detail(echo, true, true), Some(t!("Active")));
        let off = VoiceDuplexReadback { noise_selected: false, echo_selected: false, ..r };
        assert!(!applied(off, true) && !applied(off, false));
        assert!(detail(off, true, true).is_none() && detail(off, false, true).is_none());
        assert!(!r.fresh_at(r.sampled_at + Duration::from_millis(121), r.sampled_wall + Duration::from_millis(121)));
        assert!(change(&State::default(), true, true, r.scope).is_none());
    }

    #[test]
    fn m27u_duplex_friend_room_handoff_retires_old_capture_and_echo_reference() {
        let base = sample();
        let friend_call = base.scope.call;
        let friend_read = VoiceDuplexReadback { echo_applied: true, ..base };
        let mut state = State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = friend_call.session.account;
        state.account = "synthetic".into();
        state.friends.insert(3, Relationship::Friend);
        state.chat_groups.insert(11, model::ChatGroup {
            id: 11,
            rooms: vec![model::ChatRoomChannel { id: 12, voice_allowed: true, ..Default::default() }],
            ..Default::default()
        });
        state.voice_session_scope = Some(friend_call.session);
        state.voice_call_scope = Some(friend_call);
        state.voice.call = Some(Call {
            target: friend_call.target, phase: CallPhase::InCall, muted: false, deaf: false,
            people: vec![], mic_problem: None, speaker_problem: None,
        });
        state.voice_settings.output_volume = 1.0;
        state.voice_settings.readback.session = Some(friend_call.session);
        state.voice_settings.readback.capture = Some((friend_call, friend_read.scope.capture));
        state.voice_settings.readback.duplex_stream = friend_read.scope.stream;
        state.voice_settings.readback.duplex = Some(friend_read);
        state.voice_settings.readback.input_device.verified_route = Some((friend_call, "mic".into()));
        state.voice_settings.readback.output_device.verified_route = Some((friend_call, "out".into()));
        assert!(observed_at(&state, friend_read.sampled_at, friend_read.sampled_wall).is_some());
        assert!(reference_current(&state, friend_read));

        // Switch to a group room: old friend duplex readback and echo reference must not carry over.
        let room_call = VoiceCallScope {
            generation: friend_call.generation + 1,
            target: CallTarget::Room { group: 11, room: 12 },
            ..friend_call
        };
        state.voice_call_scope = Some(room_call);
        state.voice.call.as_mut().unwrap().target = room_call.target;
        state.voice.call.as_mut().unwrap().muted = true;
        assert!(observed_at(&state, friend_read.sampled_at, friend_read.sampled_wall).is_none());
        assert!(!reference_current(&state, friend_read));
        assert!(!change_allowed_at(&state, true, false, friend_read.scope,
            friend_read.sampled_at, friend_read.sampled_wall));

        // Even after unmuting and opening room capture, old friend duplex scope stays rejected
        // until a room-scoped duplex readback and output reference arrive.
        let room_scope = VoiceDuplexScope { call: room_call, capture: 7, stream: 8 };
        let room_read = VoiceDuplexReadback { scope: room_scope, echo_applied: true, ..friend_read };
        state.voice.call.as_mut().unwrap().muted = false;
        state.voice_settings.readback.capture = Some((room_call, room_scope.capture));
        state.voice_settings.readback.input_device.verified_route = Some((room_call, "mic".into()));
        assert!(observed_at(&state, room_read.sampled_at, room_read.sampled_wall).is_none());
        state.voice_settings.readback.duplex_stream = room_scope.stream;
        state.voice_settings.readback.duplex = Some(room_read);
        assert!(observed_at(&state, room_read.sampled_at, room_read.sampled_wall).is_some());
        assert!(!reference_current(&state, room_read), "friend output route is not room echo reference");
        assert_eq!(detail(room_read, true, reference_current(&state, room_read)),
            Some(t!("Waiting for echo processing")));
        state.voice_settings.readback.output_device.verified_route = Some((room_call, "out".into()));
        assert!(reference_current(&state, room_read));
        assert_eq!(detail(room_read, true, reference_current(&state, room_read)), Some(t!("Active")));
    }
    #[test]
    fn m54j_direct_to_room_split_inventory_does_not_retain_activity() {
        use model::voice::{Participant, VoiceEvent, VoicePttActivity};
        use CallPlaybackReadout::{Off, Ready, Unverified};

        let direct = sample();
        let mut state = friend_fixture(direct);
        state.link = client::Link::Online;
        state.voice_settings.push_to_talk = true;
        state.voice_settings.push_to_talk_key = "V".into();
        state.voice_settings.input_volume = 1.0;
        state.voice_settings.output_volume = 1.0;
        let who = direct.scope.call.session.account;
        let held_direct = Participant {
            steam_id: who, talking: true,
            local_ptt_activity: Some(VoicePttActivity {
                call: direct.scope.call, capture_revision: direct.scope.capture, key: "V", key_epoch: 7,
            }),
            ..Default::default()
        };

        let call = VoiceCallScope {
            generation: direct.scope.call.generation + 1,
            target: CallTarget::Room { group: 11, room: 12 },
            ..direct.scope.call
        };
        let read = VoiceDuplexReadback {
            scope: VoiceDuplexScope { call, stream: direct.scope.stream + 1, ..direct.scope },
            echo_applied: true,
            ..direct
        };
        state.chat_groups.insert(11, model::ChatGroup {
            id: 11, rooms: vec![model::ChatRoomChannel {
                id: 12, voice_allowed: true, members_in_voice: vec![3], ..Default::default()
            }], ..Default::default()
        });
        let peer = Participant { steam_id: 3, stream_revision: 42, talking: true, ..Default::default() };
        let playing = |s: &State| participant_activity(s, call, s.voice.call.as_ref().unwrap(), &peer);
        let devices = |s: &mut State, input, output| {
            let same_caption = |id: &str| AudioDevice { id: id.into(), name: "Same headset".into() };
            s.apply(&client::Event::Voice(VoiceEvent::Devices {
                inputs: vec![same_caption(input)], outputs: vec![same_caption(output)],
            }));
        };
        state.voice_call_scope = Some(call);
        let active = state.voice.call.as_mut().unwrap();
        active.target = call.target;
        active.phase = CallPhase::Reconnecting;
        active.muted = true;
        assert_eq!(call_playback_readout(&state, call), None);
        assert_eq!(playing(&state), ParticipantActivity::Reconnecting);
        assert!(!ptt_speech_current(&state, call, &held_direct, |_, _, _| {
            panic!("held key of retired call must not reach the key witness")
        }));
        assert!(observed_at(&state, read.sampled_at, read.sampled_wall).is_none());

        // The rebuilt room has exact actor proofs; this is only a synthetic state publication.
        let active = state.voice.call.as_mut().unwrap();
        active.phase = CallPhase::InCall;
        active.muted = false;
        state.voice_settings.input = Some("old-mic".into());
        state.voice_settings.output = Some("old-out".into());
        let rb = &mut state.voice_settings.readback;
        rb.inventory_revision = Some(3);
        rb.capture = Some((call, read.scope.capture));
        rb.duplex_stream = read.scope.stream;
        rb.duplex = Some(read);
        rb.input_device.verified_route = Some((call, "old-mic".into()));
        rb.output_device.verified_route = Some((call, "old-out".into()));
        let old = state.voice_settings.clone();
        let publish = |s: &mut State| s.apply(&client::Event::Voice(VoiceEvent::Settings(old.clone())));
        devices(&mut state, "old-mic", "old-out");
        publish(&mut state);
        assert!(activity_route_current(&state, call, true));
        assert_eq!(call_playback_readout(&state, call), Some(Ready));
        assert_eq!(playing(&state), ParticipantActivity::Talking);
        assert!(reference_current(&state, read));

        // The older Settings arrives after a new inventory of identically named devices.
        devices(&mut state, "old-mic", "new-out");
        publish(&mut state);
        assert_eq!(call_playback_readout(&state, call), Some(Unverified));
        assert_eq!(playing(&state), ParticipantActivity::InCall);
        assert!(!reference_current(&state, read));
        assert!(observed_at(&state, read.sampled_at, read.sampled_wall).is_some());
        state.voice.call.as_mut().unwrap().deaf = true;
        assert_eq!(call_playback_readout(&state, call), Some(Off), "explicit safe state remains visible");
        state.voice.call.as_mut().unwrap().deaf = false;

        devices(&mut state, "new-mic", "old-out");
        publish(&mut state);
        assert!(!activity_route_current(&state, call, true));
        assert!(observed_at(&state, read.sampled_at, read.sampled_wall).is_none());
        assert_eq!(call_playback_readout(&state, call), Some(Ready));
        assert_eq!(playing(&state), ParticipantActivity::Talking, "input loss does not silence verified output");

        devices(&mut state, "new-mic", "new-out");
        let mut fresh = old.clone();
        fresh.input = Some("new-mic".into());
        fresh.output = Some("new-out".into());
        fresh.readback.inventory_revision = Some(4);
        fresh.readback.input_device.verified_route = Some((call, "new-mic".into()));
        fresh.readback.output_device.verified_route = Some((call, "new-out".into()));
        state.apply(&client::Event::Voice(VoiceEvent::Settings(fresh)));
        assert!(activity_route_current(&state, call, true));
        assert_eq!(call_playback_readout(&state, call), Some(Ready));
        assert_eq!(playing(&state), ParticipantActivity::Talking);

        state.voice.call.as_mut().unwrap().muted = true;
        assert!(!activity_route_current(&state, call, true));
        assert_eq!(call_playback_readout(&state, call), Some(Ready), "mute is not deafen");
        state.voice.call = None;
        assert_eq!(call_playback_readout(&state, call), None);
        assert!(observed_at(&state, read.sampled_at, read.sampled_wall).is_none());
    }


    #[test]
    fn m55z_default_hotplug_leave_rejoin_retires_old_device_failure() {
        use model::voice::{VoiceSettingsReceipt, VoiceEvent};
        let original = VoiceDuplexReadback { echo_applied: true, ..sample() };
        let a = original.scope.call;
        let b = VoiceCallScope { generation: a.generation + 1, ..a };
        let view = View::Friend(Some(3));
        let visit = 9;
        let mut s = friend_fixture(original);
        s.link = client::Link::Online;
        s.voice_settings.input = None;
        s.voice_settings.output = None;
        s.voice_settings.output_volume = 1.0;
        s.voice_settings.readback.inventory_revision = Some(3);
        s.voice_settings.readback.input_device.verified_route = Some((a, "old-mic".into()));
        s.voice_settings.readback.output_device.verified_route = Some((a, "old-out".into()));
        let inventory = |state: &mut State, input: Option<&str>, output: Option<&str>| {
            let item = |id: &str| AudioDevice { id: id.into(), name: "Same headset".into() };
            state.apply(&client::Event::Voice(VoiceEvent::Devices {
                inputs: input.into_iter().map(item).collect(),
                outputs: output.into_iter().map(item).collect(),
            }));
        };
        inventory(&mut s, Some("old-mic"), Some("old-out"));
        let input = |s: &State| devices(&s.voice_devices.as_ref().unwrap().0);
        let output = |s: &State| devices(&s.voice_devices.as_ref().unwrap().1);
        let a_ticket = VoiceSettingsTicket { session: a.session, call: Some(a), revision: 3, request: 20 };
        let b_ticket = VoiceSettingsTicket { session: b.session, call: Some(b), revision: 4, request: 21 };
        let noise = VoiceSettingsChange::NoiseSuppression { enabled: false, scope: original.scope };
        let receipt = |ticket, input| VoiceSettingsReceipt {
            ticket, change: if input { VoiceSettingsChange::Input(None) } else { VoiceSettingsChange::Output(None) },
            outcome: VoiceSettingsOutcome::Unavailable,
        };
        let fresh = VoiceDuplexReadback {
            scope: VoiceDuplexScope { call: b, capture: original.scope.capture + 1, stream: original.scope.stream + 1 },
            ..original
        };
        let ctx = egui::Context::default();
        assert!(microphone_permission_current(&s, a));
        assert_eq!(call_playback_readout(&s, a), Some(CallPlaybackReadout::Ready));
        assert!(observed_at(&s, original.sampled_at, original.sampled_wall).is_some());
        note_request(&ctx, view, visit, a_ticket, &noise, 1.0);
        assert_eq!(pending_feedback(&ctx, view, visit, &s, 1.1),
            (Some(t!("Waiting for confirmation")), true));

        // Unplug is a synthetic inventory event; the actor independently
        // publishes the directional fault and retires the route. Enumeration
        // alone is not a capture authorization or a failed Leave receipt.
        inventory(&mut s, None, None);
        s.voice.call.as_mut().unwrap().mic_problem = Some("synthetic old input fault".into());
        s.voice.call.as_mut().unwrap().speaker_problem = Some("synthetic old output fault".into());
        s.voice_settings.readback.input_device.verified_route = None;
        s.voice_settings.readback.output_device.verified_route = None;
        assert!(observed_at(&s, original.sampled_at, original.sampled_wall).is_none());
        assert_eq!(call_playback_readout(&s, a), Some(CallPlaybackReadout::Unavailable));
        assert!(device_route_feedback(&s, a.session, true, &input(&s)).problem);
        let retired = s.voice_settings.clone();

        // Split State/Scope departure: the old pending edit must retire even
        // before an independent settings/failure event completes.
        s.voice.call = None;
        assert_eq!(pending_feedback(&ctx, view, visit, &s, 1.2), (None, false));
        assert_eq!(call_playback_readout(&s, a), None);
        s.voice_call_scope = None;
        s.voice_settings.readback.input_device.receipt = Some(receipt(a_ticket, true));
        s.voice_settings.readback.output_device.receipt = Some(receipt(a_ticket, false));
        assert!(device_route_feedback(&s, a.session, true, &input(&s)).receipt.is_none());
        assert!(device_route_feedback(&s, a.session, false, &output(&s)).receipt.is_none());

        // Rejoin same friend, same default preference, different generation.
        // No navigation change is required for retiring the old presentation.
        s.voice_call_scope = Some(b);
        s.voice.call = Some(Call { target: b.target, phase: CallPhase::InCall, muted: true, deaf: true,
            people: vec![], mic_problem: None, speaker_problem: None });
        inventory(&mut s, Some("new-mic"), Some("new-out"));
        let mut late = retired;
        late.readback.input_device.receipt = Some(receipt(a_ticket, true));
        late.readback.output_device.receipt = Some(receipt(a_ticket, false));
        s.apply(&client::Event::Voice(VoiceEvent::Settings(late)));
        assert!(!microphone_permission_current(&s, b));
        assert_eq!(call_playback_readout(&s, b), Some(CallPlaybackReadout::Off));
        assert_eq!(call_playback_readout(&s, b).unwrap().label(), t!("Sound off"));
        assert!(observed_at(&s, fresh.sampled_at, fresh.sampled_wall).is_none());
        assert!(!reference_current(&s, original));
        assert_eq!(pending_feedback(&ctx, view, visit, &s, 1.3), (None, false));
        for (direction, options) in [(true, input(&s)), (false, output(&s))] {
            let feedback = device_route_feedback(&s, b.session, direction, &options);
            assert_eq!(feedback.status, DeviceRouteStatus::SelectedUnverified);
            assert!(feedback.receipt.is_none() && !feedback.problem);
            assert!(!direct_device_retry(&feedback, true), "old failed request must not arm a new Retry");
        }

        // Publish fresh readback of b only. Current scope and device IDs
        // prove recovery independently, without any real audio operation.
        let rb = &mut s.voice_settings.readback;
        rb.inventory_revision = Some(4);
        rb.capture = Some((b, fresh.scope.capture));
        rb.input_device.verified_route = Some((b, "new-mic".into()));
        rb.output_device.verified_route = Some((b, "new-out".into()));
        rb.duplex_stream = fresh.scope.stream;
        rb.duplex = Some(fresh);
        s.voice.call.as_mut().unwrap().muted = false;
        s.voice.call.as_mut().unwrap().deaf = false;
        assert!(microphone_permission_current(&s, b));
        assert!(activity_route_current(&s, b, true));
        assert_eq!(call_playback_readout(&s, b), Some(CallPlaybackReadout::Ready));
        assert!(observed_at(&s, fresh.sampled_at, fresh.sampled_wall).is_some());
        assert!(reference_current(&s, fresh));
        assert!(output_change_failure(&s, b).is_none());
        for (direction, options) in [(true, input(&s)), (false, output(&s))] {
            let feedback = device_route_feedback(&s, b.session, direction, &options);
            assert_eq!(feedback.status, DeviceRouteStatus::Confirmed("Same headset"));
            assert!(feedback.receipt.is_none() && !feedback.problem);
        }
        // A late failure for a must not settle b's independent processing edit.
        let change = VoiceSettingsChange::NoiseSuppression { enabled: false, scope: fresh.scope };
        note_request(&ctx, view, visit, b_ticket, &change, 2.0);
        s.voice_settings.readback.receipt = Some(receipt(a_ticket, true));
        assert_eq!(pending_feedback(&ctx, view, visit, &s, 2.1),
            (Some(t!("Waiting for confirmation")), true));
        // A real current output fault is shown, while fresh input continues.
        s.voice.call.as_mut().unwrap().speaker_problem = Some("synthetic current output fault".into());
        s.voice_settings.readback.output_device.receipt = Some(receipt(b_ticket, false));
        assert_eq!(call_playback_readout(&s, b), Some(CallPlaybackReadout::Unavailable));
        assert_eq!(call_playback_readout(&s, b).unwrap().label(), t!("Speakers unavailable"));
        assert_eq!(output_change_failure(&s, b), Some(t!("Device or stream unavailable. Kept the previous setting.")));
        assert!(observed_at(&s, fresh.sampled_at, fresh.sampled_wall).is_some());
        assert_eq!(detail(fresh, true, reference_current(&s, fresh)), Some(t!("Waiting for echo processing")));
        assert_eq!(detail(fresh, false, reference_current(&s, fresh)), Some(t!("Active")));
        let out = output(&s);
        let feedback = device_route_feedback(&s, b.session, false, &out);
        assert!(feedback.problem && direct_device_retry(&feedback, true));
        s.voice.call.as_mut().unwrap().speaker_problem = None;
        s.voice_settings.readback.output_device.receipt = None;
        assert!(reference_current(&s, fresh));
        s.voice_settings.readback.receipt = Some(VoiceSettingsReceipt {
            ticket: b_ticket, change, outcome: VoiceSettingsOutcome::SelectedForCapture,
        });
        assert_eq!(pending_feedback(&ctx, view, visit, &s, 2.2), (None, false));
        s.voice.call.as_mut().unwrap().muted = true;
        assert!(observed_at(&s, fresh.sampled_at, fresh.sampled_wall).is_none());
        assert_eq!(call_playback_readout(&s, b), Some(CallPlaybackReadout::Ready));
    }
}
