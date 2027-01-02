//! Launcher-owned, receipt-driven Mono Audio settings row.
use super::*;
use crate::bigpicture::system::audio_mixer::mono::{MonoController, MonoFailure, MonoSnapshot, PhysicalOutput};

type Observed = MonoSnapshot;

const ROW_KEY: &str = "disp-acc-mono-audio";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Visit {
    viewport: egui::ViewportId,
    visit: u64,
    opened: u64,
    // A release belongs to the layout in which the press was presented.
    // ViewportId alone does not change on resize or a new display scale.
    layout: [u32; 5],
}

impl Visit {
    fn for_frame(ctx: &egui::Context, visit: u64, opened: u64) -> Self {
        let r = ctx.content_rect();
        Self { viewport: ctx.viewport_id(), visit, opened,
            layout: [ctx.pixels_per_point(), r.min.x, r.min.y, r.max.x, r.max.y].map(f32::to_bits) }
    }

    fn capture(bp: &BigPicture, ctx: &egui::Context) -> Option<Self> {
        (bp.active && bp.is_steam_skin() && !bp.in_game()
            && bp.page() == Page::Settings && bp.settings.section == ACCESSIBILITY
            && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings))
            .then(|| Self::for_frame(ctx, bp.page_focus_epoch, bp.page_since.to_bits()))
    }

    fn current(self, bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
        Self::capture(bp, ctx) == Some(self) && !f.app.demo && !f.app.exiting
            && !settings_dropdown_open(bp) && !ctx.will_discard()
            && ctx.current_pass_index() == 0 && crate::bigpicture::handoff::focused(ctx)
            && bp.w21_settings_body_confirm_scope()
            && bp.focus.current == Some(Id::unique(("bp-set-row", ACCESSIBILITY, ROW_KEY)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Presented {
    visit: Visit,
    frame: u64,
    actual: Observed,
    blocked: bool,
}

#[derive(Debug, Default)]
struct EdgeFence {
    shown: Option<Presented>,
    last_request: Option<(Visit, u64)>,
    retire_pointer: bool,
    off_output: Option<PhysicalOutput>,
}
impl EdgeFence {
    // A refreshed sample of the exact same live lease is not a new route.
    // Losing it even briefly retires the previous presentation and held edge.
    fn observe_output(&mut self, actual: Observed, output: Option<&PhysicalOutput>, now: std::time::Instant) -> bool {
        let needs_output = !actual.pending && !actual.enabled;
        let current = output.filter(|o| needs_output && o.current(now));
        let unchanged = match (&self.off_output, current) {
            (None, None) => true,
            (Some(old), Some(new)) => old.same_route(new),
            _ => false,
        };
        if !unchanged { self.shown = None; }
        self.off_output = current.cloned();
        !needs_output || current.is_some()
    }

    fn output_current(&self, actual: Observed, output: Option<&PhysicalOutput>, now: std::time::Instant) -> bool {
        actual.enabled || self.off_output.as_ref().zip(output)
            .is_some_and(|(held, live)| live.current(now) && held.same_route(live))
    }

    fn present_frame(&mut self, visit: Option<Visit>, actual: Observed, ctx: &egui::Context)
        -> (Option<Presented>, bool)
    {
        let (down, edge) = ctx.input(|i| (i.pointer.primary_down(),
            i.pointer.primary_pressed() || i.pointer.primary_released()));
        (self.present(visit, ctx.cumulative_frame_nr(), actual, down, edge), down)
    }

    fn present(&mut self, visit: Option<Visit>, frame: u64, actual: Observed,
        down: bool, edge: bool) -> Option<Presented>
    {
        let Some(visit) = visit else {
            self.shown = None;
            self.retire_pointer |= down || edge;
            return None;
        };
        let previous = self.shown;
        let changed = !previous.is_some_and(|old| old.visit == visit
            && frame >= old.frame && frame <= old.frame.saturating_add(1)
            && old.actual == actual);
        self.retire_pointer |= (changed || actual.pending) && (down || edge);
        let blocked = changed || actual.pending
            || previous.is_some_and(|old| old.frame == frame && old.blocked)
            || (self.retire_pointer && (down || edge));
        if !down && !edge { self.retire_pointer = false; }
        let shown = Presented { visit, frame, actual, blocked };
        self.shown = Some(shown);
        Some(shown)
    }

    fn accept(&mut self, shown: Presented, live: Observed, admitted: bool) -> Option<bool> {
        if !admitted || shown.blocked || shown.actual.pending || shown.actual != live
            || self.shown != Some(shown) || self.last_request == Some((shown.visit, shown.frame))
        {
            return None;
        }
        self.last_request = Some((shown.visit, shown.frame));
        // Retry is an explicit inverse of confirmed routing, never of
        // a speculative desired/pending value.
        Some(!live.enabled)
    }
}

/// Persistent for the launcher SettingsState lifetime, NOT the Accessibility
/// page, focus, render pass or drawer. Back never silently toggles audio.
/// Core owns reversible graph resources and session-release cleanup.
#[derive(Default, Debug)]
pub(super) struct Panel {
    controller: MonoController,
    edge: EdgeFence,
}

fn native_supported() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
}

fn description(actual: Observed, supported: bool, active_visit: bool) -> String {
    let note = t!("Combine all channels into one audio channel that plays on all speakers.");
    let status = if !supported || !active_visit { Some(t!("Unavailable").to_owned()) }
        else if actual.pending { Some(t!("Pending").to_owned()) }
        else { match actual.failure {
            Some(MonoFailure::Activation) => Some(format!("{} · {}", t!("Failed"), t!("Try again"))),
            // An old endpoint has lost its receipt. Retry is a fresh
            // explicit request against current output, not an auto-restore.
            Some(MonoFailure::Readback | MonoFailure::Cleanup) => Some(format!("{} · {}", t!("Readback unavailable"), t!("Try again"))),
            None => None,
        } };
    status.map_or_else(|| note.to_owned(), |status| format!("{note} · {status}"))
}

fn readback_repaint(actual: Observed) -> Option<std::time::Duration> {
    if actual.pending {
        Some(std::time::Duration::from_millis(100))
    } else {
        actual.enabled.then_some(std::time::Duration::from_millis(400))
    }
}

// Only the visible Off row requests read-only discovery. An input edge
// may recheck the exact observation, never queue a probe or choose a route.
fn current_output(bp: &BigPicture, visit: Visit) -> Option<PhysicalOutput> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { bp.system.current_mono_output((visit.visit, visit.opened), &bp.sys_status.controls) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (bp, visit); None }
}

fn request_output(bp: &mut BigPicture, ctx: &egui::Context, visit: Visit) -> Option<PhysicalOutput> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { bp.system.request_mono_output(ctx, (visit.visit, visit.opened), &bp.sys_status.controls) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (bp, ctx, visit); None }
}

pub(super) fn row(bp: &mut BigPicture, ctx: &egui::Context) -> Row {
    let visit = Visit::capture(bp, ctx).filter(|_| crate::bigpicture::handoff::focused(ctx));
    let supported = native_supported();
    let actual = bp.settings.mono_audio.controller.snapshot();
    let output = visit.filter(|_| supported && !actual.enabled && !actual.pending)
        .and_then(|v| request_output(bp, ctx, v));
    let panel = &mut bp.settings.mono_audio;
    let authorized = panel.edge.observe_output(actual, output.as_ref(), std::time::Instant::now());
    let (shown, down) = panel.edge.present_frame(visit.filter(|_| supported && authorized), actual, ctx);
    let enabled = shown.is_some_and(|shown| !shown.blocked && !shown.actual.pending);
    // An idle page must retire a checked switch when the worker loses the
    // route. Repaint from shared readback only while this visit is visible and
    // the route is confirmed or settling; don't start a system poll.
    if supported && visit.is_some() {
        if let Some(delay) = readback_repaint(actual) {
            ctx.request_repaint_after(delay);
        }
    }
    if shown.is_some_and(|shown| shown.blocked) && !actual.pending && !down {
        ctx.request_repaint();
    }
    toggle_enabled(ROW_KEY, t!("Mono Audio"), &description(actual, supported, visit.is_some() && authorized),
        actual.enabled, enabled, act(move |bp, f, ctx| {
            let Some(shown) = shown else { return; };
            let admitted = native_supported() && shown.frame == ctx.cumulative_frame_nr()
                && shown.visit.current(bp, f, ctx);
            let live = bp.settings.mono_audio.controller.snapshot();
            let live_output = if !live.enabled && !live.pending { current_output(bp, shown.visit) } else { None };
            let panel = &mut bp.settings.mono_audio;
            let same = panel.edge.output_current(live, live_output.as_ref(), std::time::Instant::now());
            if let Some(desired) = panel.edge.accept(shown, live, admitted && same) {
                panel.controller.request_if_current(live, desired, live_output);
            }
            // Repaint only from real receipt, no speculative checkmark.
            ctx.request_repaint();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn visit() -> Visit {
        Visit { viewport: egui::ViewportId::ROOT, visit: 1, opened: 2, layout: [0; 5] }
    }


    // The backend reducer is exercised independently using these exact
    // snapshots; the row contract also accepts a completely synthetic stream.
    pub(super) fn m52t_replay_mono_route_submit_results(states: [Observed; 13]) {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let now=std::time::Instant::now();
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let epoch=crate::bigpicture::system::Controls::settings_output_epoch();
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let epoch=0;
        let route=|serial,port:&str| PhysicalOutput {
            target:SettingsAudioTarget{server:SettingsAudioServer{cookie:7,socket_device:9,socket_inode:11},
                kind:SettingsAudioKind::Output,index:5,serial,name:"same-output".into()},
            port:Some(port.into()),epoch,lease:Arc::new(AtomicBool::new(true)),sampled_at:now,
        };
        let speaker=route(41,"speaker");
        let bluetooth=route(42,"bluetooth");
        // Same physical speaker and display name on return, fresh authority.
        let returned=route(41,"speaker");
        let ctx=egui::Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut tx=crate::test_textures::FrameTextures::default();
        let mut gate=EdgeFence::default();
        let pos=egui::pos2(160.,90.);
        let pointer=|pressed| Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        let touch=|id,phase| Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(id),phase,pos,force:None};
        let mut draw=|gate:&mut EdgeFence, state:Observed, output:Option<&PhysicalOutput>, events:Vec<Event>| {
            let known=gate.observe_output(state,output,now);
            let mut outstate=None;
            let mut output_frame=ctx.run_ui(egui::RawInput{focused:true,events,..Default::default()},|ui|{
                let shown=gate.present_frame(known.then(||Visit::for_frame(ui.ctx(),1,2)),state,ui.ctx()).0;
                outstate=shown;
            });
            tx.finish(&mut output_frame);
            (outstate.unwrap(),description(state,true,known))
        };
        let mut request=|gate:&mut EdgeFence, shown:Presented, state:Observed, output:Option<&PhysicalOutput>|{
            let valid=gate.output_current(state,output,now);
            gate.accept(shown,state,valid)
        };
        // A first explicit request; rendering remains confirmed Off.
        draw(&mut gate,states[0],Some(&speaker),vec![]);
        draw(&mut gate,states[0],Some(&speaker),vec![Event::PointerMoved(pos),pointer(true)]);
        let first=draw(&mut gate,states[0],Some(&speaker),vec![pointer(false)]).0;
        assert_eq!(request(&mut gate,first,states[0],Some(&speaker)),Some(true));
        assert_eq!(request(&mut gate,first,states[0],Some(&speaker)),None);
        speaker.lease.store(false,Ordering::Release);
        let (pending,copy)=draw(&mut gate,states[1],Some(&bluetooth),
            vec![touch(2,TouchPhase::Start),Event::PointerMoved(pos),pointer(true)]);
        assert!(!pending.actual.enabled && pending.actual.pending && copy.contains(t!("Pending")));
        assert!(!copy.contains(t!("Try again")));
        assert_eq!(request(&mut gate,first,states[1],Some(&bluetooth)),None);
        let (late,copy)=draw(&mut gate,states[2],Some(&bluetooth),vec![touch(2,TouchPhase::End),pointer(false)]);
        assert!(late.blocked && !late.actual.enabled && copy.contains(t!("Try again")));
        assert_eq!(request(&mut gate,late,states[2],Some(&bluetooth)),None);
        draw(&mut gate,states[2],Some(&bluetooth),vec![]);
        draw(&mut gate,states[2],Some(&bluetooth),vec![pointer(true)]);
        let retry=draw(&mut gate,states[2],Some(&bluetooth),vec![pointer(false)]).0;
        assert_eq!(request(&mut gate,retry,states[2],Some(&bluetooth)),Some(true));
        assert_eq!(request(&mut gate,retry,states[2],Some(&bluetooth)),None);
        assert_eq!(states[3],states[4],"retired A cleanup cannot change B pending");
        for state in [states[3],states[4]] {
            let (shown,copy)=draw(&mut gate,state,None,vec![]);
            assert!(shown.blocked && !shown.actual.enabled && copy.contains(t!("Pending")));
            assert!(!copy.contains(t!("Try again")));
            assert_eq!(request(&mut gate,retry,state,None),None);
        }
        assert_eq!(states[5],states[6],"late A result cannot change B's new On receipt");
        draw(&mut gate,states[5],None,vec![]);
        let (on,copy)=draw(&mut gate,states[6],None,vec![pointer(true)]);
        assert!(on.actual.enabled && !on.blocked && !copy.contains(t!("Try again")));
        bluetooth.lease.store(false,Ordering::Release);
        let (retiring,copy)=draw(&mut gate,states[7],Some(&returned),vec![]);
        assert!(!retiring.actual.enabled && retiring.blocked && copy.contains(t!("Pending")));
        let late=draw(&mut gate,states[8],Some(&returned),vec![pointer(false)]).0;
        assert!(late.blocked && !late.actual.enabled);
        assert_eq!(request(&mut gate,on,states[8],Some(&returned)),None);
        assert_eq!(request(&mut gate,late,states[8],Some(&returned)),None);
        // Two explicit retries on the same returned route fail to change the
        // visible switch. The input epoch changes even when the caption does not.
        let mut last=None;
        for (ready,pending,failed) in [(states[8],states[9],states[10]),(states[10],states[11],states[12])] {
            draw(&mut gate,ready,Some(&returned),vec![]);
            draw(&mut gate,ready,Some(&returned),vec![pointer(true)]);
            let (fresh,copy)=draw(&mut gate,ready,Some(&returned),vec![pointer(false)]);
            assert!(copy.contains(t!("Try again")) && !fresh.actual.enabled);
            if let Some(old)=last {assert_eq!(request(&mut gate,old,ready,Some(&returned)),None);}
            assert_eq!(request(&mut gate,fresh,ready,Some(&returned)),Some(true));
            assert_eq!(request(&mut gate,fresh,ready,Some(&returned)),None);
            let busy=draw(&mut gate,pending,None,vec![]).0;
            assert!(busy.blocked && !busy.actual.enabled);
            let (failed_show,copy)=draw(&mut gate,failed,Some(&returned),vec![]);
            assert!(failed_show.blocked && !failed_show.actual.enabled && copy.contains(t!("Try again")));
            assert_eq!(request(&mut gate,fresh,failed,Some(&returned)),None);
            last=Some(fresh);
        }
        assert_eq!(description(states[10],true,true),description(states[12],true,true));
        assert_ne!(states[10].input_epoch,states[12].input_epoch);
    }

    #[test]
    fn m52t_mono_route_submit_late_receipt_and_equal_failure_retry() {
        let off=Observed::default();
        let pending=|input_epoch| Observed{pending:true,input_epoch,..off};
        let failed=|input_epoch,failure|Observed{input_epoch,failure:Some(failure),..off};
        let on=Observed{enabled:true,input_epoch:2,..off};
        m52t_replay_mono_route_submit_results([
            off,pending(1),failed(1,MonoFailure::Activation),pending(2),pending(2),
            on,on,pending(3),failed(3,MonoFailure::Readback),pending(4),failed(4,MonoFailure::Activation),
            pending(5),failed(5,MonoFailure::Activation),
        ]);
    }



    pub(super) fn m55g_mono_rename_exit_replay(states: [Observed; 10]) {
        use std::sync::{Arc, atomic::AtomicBool};
        use std::time::{Duration, Instant};
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        let now = Instant::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let epoch = crate::bigpicture::system::Controls::settings_output_epoch();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let epoch = 0;
        let a = PhysicalOutput {
            target: SettingsAudioTarget {
                server: SettingsAudioServer { cookie: 31, socket_device: 32, socket_inode: 33 },
                kind: SettingsAudioKind::Output, index: 7, serial: 99, name: "fixture-speaker".into(),
            },
            port: Some("fixture-port".into()), epoch,
            lease: Arc::new(AtomicBool::new(true)), sampled_at: now,
        };
        // Name-only retarget, same numerical identity and authority object.
        let b = PhysicalOutput {
            target: SettingsAudioTarget { name: "fixture-bluetooth".into(), ..a.target.clone() },
            ..a.clone()
        };
        let c = PhysicalOutput {
            target: SettingsAudioTarget { name: "fixture-returned".into(), serial: 100, ..b.target.clone() },
            lease: Arc::new(AtomicBool::new(true)), ..b.clone()
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut gate = EdgeFence::default();
        let pos = egui::pos2(130.0, 80.0);
        let pointer = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE };
        let mut draw = |gate: &mut EdgeFence, page: Option<u64>, state: Observed,
                        output: Option<&PhysicalOutput>, events: Vec<egui::Event>| {
            let known = gate.observe_output(state, output, now);
            let mut shown = None;
            let mut frame = ctx.run_ui(egui::RawInput { focused: true, events, ..Default::default() }, |ui| {
                let visit = page.filter(|_| known).map(|v| Visit::for_frame(ui.ctx(), v, v));
                shown = gate.present_frame(visit, state, ui.ctx()).0;
            });
            textures.finish(&mut frame);
            (shown, description(state, true, page.is_some() && known))
        };
        let submit = |gate: &mut EdgeFence, shown: Presented, actual: Observed, output: Option<&PhysicalOutput>| {
            let admitted = gate.output_current(actual, output, now);
            gate.accept(shown, actual, admitted)
        };
        let off = states[0];
        draw(&mut gate, Some(1), off, Some(&a), vec![]);
        let held = draw(&mut gate, Some(1), off, Some(&a),
            vec![egui::Event::PointerMoved(pos), pointer(true)]).0.unwrap();
        assert!(!held.blocked);
        assert!(a.current(now) && b.current(now));
        assert!(!gate.output_current(off, Some(&b), now));
        assert_eq!(submit(&mut gate, held, off, Some(&b)), None);
        let renamed = draw(&mut gate, Some(1), off, Some(&b), vec![pointer(false)]).0.unwrap();
        assert!(renamed.blocked);
        assert_eq!(submit(&mut gate, renamed, off, Some(&b)), None);
        draw(&mut gate, Some(1), off, Some(&b), vec![]);
        draw(&mut gate, Some(1), off, Some(&b), vec![pointer(true)]);
        let fresh = draw(&mut gate, Some(1), off, Some(&b), vec![pointer(false)]).0.unwrap();
        assert_eq!(submit(&mut gate, fresh, off, Some(&b)), Some(true));
        assert_eq!(submit(&mut gate, fresh, off, Some(&b)), None);

        let (busy, note) = draw(&mut gate, Some(1), states[1], None, vec![]);
        assert!(busy.unwrap().blocked && !states[1].enabled && note.contains(t!("Pending")));
        assert_eq!(readback_repaint(states[1]), Some(Duration::from_millis(100)));
        draw(&mut gate, Some(1), states[2], None, vec![]);
        draw(&mut gate, Some(1), states[2], None, vec![pointer(true)]);
        let on = draw(&mut gate, Some(1), states[2], None, vec![pointer(false)]).0.unwrap();
        assert!(on.actual.enabled);
        assert_eq!(submit(&mut gate, on, states[2], None), Some(false));

        // Explicit Off in flight may still have a confirmed On receipt.
        // Leaving the page is not an operation, nor does it discard that receipt.
        let (settling, note) = draw(&mut gate, Some(1), states[3], None, vec![pointer(true)]);
        let settling = settling.unwrap();
        assert!(settling.actual.enabled && settling.actual.pending && settling.blocked);
        assert!(note.contains(t!("Pending")) && !note.contains(t!("Unavailable")));
        assert_eq!(submit(&mut gate, settling, states[3], None), None);
        assert!(draw(&mut gate, None, states[3], None, vec![]).0.is_none());
        let (returned, note) = draw(&mut gate, Some(2), states[4], None, vec![pointer(false)]);
        let returned = returned.unwrap();
        assert!(!returned.actual.enabled && returned.actual.pending && returned.blocked);
        assert!(note.contains(t!("Pending")) && !note.contains(t!("Try again")));
        assert!(!note.contains(t!("Unavailable")));
        assert_eq!(submit(&mut gate, on, states[4], None), None);
        assert_eq!(submit(&mut gate, returned, states[4], None), None);

        // Failure of the old cleanup: recovered output has its own identity.
        let (failed, note) = draw(&mut gate, Some(2), states[5], Some(&c), vec![]);
        assert!(failed.unwrap().blocked && !states[5].enabled && !states[5].pending);
        assert!(note.contains(t!("Readback unavailable")) && note.contains(t!("Try again")));
        for (failed, pending) in [(states[5], states[6]), (states[7], states[8])] {
            draw(&mut gate, Some(2), failed, Some(&c), vec![]);
            draw(&mut gate, Some(2), failed, Some(&c), vec![pointer(true)]);
            let retry = draw(&mut gate, Some(2), failed, Some(&c), vec![pointer(false)]).0.unwrap();
            assert_eq!(submit(&mut gate, retry, failed, Some(&c)), Some(true));
            assert_eq!(submit(&mut gate, retry, failed, Some(&c)), None);
            let (busy, note) = draw(&mut gate, Some(2), pending, None, vec![]);
            assert!(busy.unwrap().blocked && note.contains(t!("Pending")) && !note.contains(t!("Try again")));
            assert_eq!(submit(&mut gate, retry, pending, None), None);
        }
        draw(&mut gate, Some(2), states[9], None, vec![]);
        let (live, note) = draw(&mut gate, Some(2), states[9], None, vec![]);
        let live = live.unwrap();
        assert!(live.actual.enabled && !live.blocked && !note.contains(t!("Pending")));
        assert_eq!(readback_repaint(states[9]), Some(Duration::from_millis(400)));
        assert_eq!(submit(&mut gate, live, states[9], None), Some(false));
        assert_eq!(submit(&mut gate, live, states[9], None), None);
    }

    #[test]
    fn m55g_mono_name_cutover_pending_off_back_and_retry() {
        let off = Observed::default();
        m55g_mono_rename_exit_replay([
            off,
            Observed { pending: true, input_epoch: 1, ..off },
            Observed { enabled: true, input_epoch: 1, ..off },
            Observed { enabled: true, pending: true, input_epoch: 2, ..off },
            Observed { pending: true, input_epoch: 2, ..off },
            Observed { failure: Some(MonoFailure::Cleanup), input_epoch: 3, ..off },
            Observed { pending: true, input_epoch: 4, ..off },
            Observed { failure: Some(MonoFailure::Activation), input_epoch: 4, ..off },
            Observed { pending: true, input_epoch: 5, ..off },
            Observed { enabled: true, input_epoch: 5, ..off },
        ]);
    }



    // The backend can expire and reattest the same route between two UI
    // frames. A recovered checked switch must not reuse the old held edge.
    pub(super) fn m56w_hidden_receipt_expiry_and_recovery(states: [Observed; 8]) {
        use std::sync::{Arc, atomic::AtomicBool};
        use std::time::Instant;
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let at = Instant::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let epoch = crate::bigpicture::system::Controls::settings_output_epoch();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let epoch = 0;
        let replacement = PhysicalOutput {
            target: SettingsAudioTarget {
                server: SettingsAudioServer { cookie: 51, socket_device: 52, socket_inode: 53 },
                kind: SettingsAudioKind::Output, index: 4, serial: 89, name: "fixture-returned".into(),
            },
            port: Some("fixture-output".into()), epoch,
            lease: Arc::new(AtomicBool::new(true)), sampled_at: at,
        };
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut gate = EdgeFence::default();
        let p = egui::pos2(150., 80.);
        let ptr = |pressed| Event::PointerButton { pos:p, button:PointerButton::Primary,
            pressed, modifiers:Modifiers::NONE };
        let touch = |phase| Event::Touch { device_id:egui::TouchDeviceId(3),
            id:egui::TouchId(13), phase, pos:p, force:None };
        let mut draw = |gate:&mut EdgeFence, state:Observed,
                        output:Option<&PhysicalOutput>, events:Vec<Event>| {
            let known=gate.observe_output(state,output,at);
            let mut result=None;
            let mut frame=ctx.run_ui(egui::RawInput { focused:true, events, ..Default::default() }, |ui| {
                result=gate.present_frame(known.then(||Visit::for_frame(ui.ctx(),1,2)),state,ui.ctx()).0;
            });
            textures.finish(&mut frame);
            result.unwrap()
        };
        let submit = |gate:&mut EdgeFence, shown:Presented, actual:Observed, output:Option<&PhysicalOutput>| {
            let valid=gate.output_current(actual,output,at);
            gate.accept(shown,actual,valid)
        };
        let [on,expired,renewed,off_pending,cleanup_failed,new_pending,new_on,late] = states;
        assert!(on.enabled && !on.pending && !expired.enabled && expired.pending);
        assert!(renewed.enabled && !renewed.pending);
        assert_ne!(on.input_epoch,renewed.input_epoch);
        draw(&mut gate,on,None,vec![]);
        let held=draw(&mut gate,on,None,vec![touch(TouchPhase::Start),Event::PointerMoved(p),ptr(true)]);
        assert!(!held.blocked);
        // Callback reads an expired receipt even though the busy frame was
        // never painted. A background refresh can then yield another On.
        assert_eq!(submit(&mut gate,held,expired,None),None);
        assert_eq!(submit(&mut gate,held,renewed,None),None);
        let old_release=draw(&mut gate,renewed,None,vec![touch(TouchPhase::End),ptr(false)]);
        assert!(old_release.blocked);
        assert_eq!(submit(&mut gate,old_release,renewed,None),None);
        let neutral=draw(&mut gate,renewed,None,vec![]);
        assert!(!neutral.blocked);
        let controller=draw(&mut gate,renewed,None,vec![]);
        // The real row click closure may be reached by both controller and
        // pointer in one frame. No actual command is sent in this fixture.
        assert_eq!(submit(&mut gate,controller,renewed,None),Some(false));
        assert_eq!(submit(&mut gate,controller,renewed,None),None);
        let same=gate.present(Some(controller.visit),controller.frame,renewed,false,false).unwrap();
        assert_eq!(submit(&mut gate,same,renewed,None),None);
        let pending=draw(&mut gate,off_pending,None,vec![]);
        assert!(pending.actual.enabled && pending.blocked);
        assert_eq!(submit(&mut gate,controller,off_pending,None),None);
        let failed=draw(&mut gate,cleanup_failed,Some(&replacement),vec![]);
        assert!(failed.blocked && !failed.actual.enabled);
        assert!(description(cleanup_failed,true,true).contains(t!("Readback unavailable")));
        assert_eq!(submit(&mut gate,failed,cleanup_failed,Some(&replacement)),None);
        draw(&mut gate,cleanup_failed,Some(&replacement),vec![]);
        draw(&mut gate,cleanup_failed,Some(&replacement),vec![touch(TouchPhase::Start),ptr(true)]);
        let fresh=draw(&mut gate,cleanup_failed,Some(&replacement),vec![touch(TouchPhase::End),ptr(false)]);
        assert_eq!(submit(&mut gate,fresh,cleanup_failed,Some(&replacement)),Some(true));
        assert_eq!(submit(&mut gate,fresh,cleanup_failed,Some(&replacement)),None);
        let pending=draw(&mut gate,new_pending,None,vec![]);
        assert!(pending.blocked && !pending.actual.enabled);
        assert_eq!(submit(&mut gate,fresh,new_pending,None),None);
        assert_eq!(new_on,late,"old worker's late completion cannot invalidate new receipt");
        draw(&mut gate,new_on,None,vec![]);
        let confirmed=draw(&mut gate,late,None,vec![]);
        assert!(confirmed.actual.enabled && !confirmed.blocked);
        assert_eq!(submit(&mut gate,controller,late,None),None);
        assert_eq!(submit(&mut gate,confirmed,late,None),Some(false));
        assert_eq!(submit(&mut gate,confirmed,late,None),None);
    }

    #[test]
    fn m56w_mono_ui_hidden_receipt_expiry_and_same_frame_duplicate() {
        let off=Observed::default();
        m56w_hidden_receipt_expiry_and_recovery([
            Observed{enabled:true,input_epoch:1,..off},
            Observed{pending:true,input_epoch:1,..off},
            Observed{enabled:true,input_epoch:2,..off},
            Observed{enabled:true,pending:true,input_epoch:3,..off},
            Observed{failure:Some(MonoFailure::Cleanup),input_epoch:4,..off},
            Observed{pending:true,input_epoch:5,..off},
            Observed{enabled:true,input_epoch:5,..off},
            Observed{enabled:true,input_epoch:5,..off},
        ]);
    }

    #[test]
    fn w53_m34k_mono_off_held_release_requires_current_physical_output() {
        use std::sync::{Arc, atomic::AtomicBool};
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        let now = std::time::Instant::now();
        let target = SettingsAudioTarget {
            server: SettingsAudioServer { cookie: 7, socket_device: 9, socket_inode: 11 },
            kind: SettingsAudioKind::Output, index: 5, serial: 50, name: "equal-name".into(),
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let epoch = crate::bigpicture::system::Controls::settings_output_epoch();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let epoch = 0;
        let a = PhysicalOutput { target, port: Some("speaker".into()), epoch,
            lease: Arc::new(AtomicBool::new(true)), sampled_at: now };
        let mut b = a.clone();
        b.target.serial += 1; // recycled Pulse index and native name; same visible row
        b.lease = Arc::new(AtomicBool::new(true));
        let off = Observed::default();
        let mut fence = EdgeFence::default();
        let frame = |f: &mut EdgeFence, key: Option<Visit>, at, state, out: Option<&PhysicalOutput>, down, edge| {
            let ok = f.observe_output(state, out, now);
            f.present(key.filter(|_| ok), at, state, down, edge)
        };
        frame(&mut fence, Some(visit()), 1, off, Some(&a), false, false);
        let held = frame(&mut fence, Some(visit()), 2, off, Some(&a), true, true).unwrap();
        assert!(!held.blocked && !fence.output_current(off, Some(&b), now));
        let released = frame(&mut fence, Some(visit()), 3, off, Some(&b), false, true).unwrap();
        assert!(released.blocked);
        assert_eq!(fence.accept(held, off, true), None);
        assert_eq!(fence.accept(released, off, true), None);
        assert!(frame(&mut fence, Some(visit()), 4, off, None, true, true).is_none());
        let back = frame(&mut fence, Some(visit()), 5, off, Some(&b), false, true).unwrap();
        assert_eq!(fence.accept(back, off, true), None);
        frame(&mut fence, Some(visit()), 6, off, Some(&b), false, false);
        let press = frame(&mut fence, Some(visit()), 7, off, Some(&b), true, true).unwrap();
        assert!(!press.blocked);
        let fresh = frame(&mut fence, Some(visit()), 8, off, Some(&b), false, true).unwrap();
        assert!(fence.output_current(off, Some(&b), now));
        assert_eq!(fence.accept(fresh, off, true), Some(true));
        b.lease.store(false, std::sync::atomic::Ordering::Release);
        assert!(!fence.output_current(off, Some(&b), now));
        // Off revokes an already owned lease. Physical observation is normally
        // absent because our virtual inlet, not the hardware, is default.
        let on = Observed { enabled: true, input_epoch: 1, ..off };
        frame(&mut fence, Some(visit()), 9, on, None, false, false);
        frame(&mut fence, Some(visit()), 10, on, None, true, true);
        let on_release = frame(&mut fence, Some(visit()), 11, on, None, false, true).unwrap();
        assert!(fence.output_current(on, None, now));
        assert_eq!(fence.accept(on_release, on, true), Some(false));
    }


    #[test]
    fn same_physical_identity_with_replaced_authority_retires_old_release() {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        use std::time::{Duration, Instant};
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        use egui::{Event, Modifiers, PointerButton};

        let at = Instant::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let epoch = crate::bigpicture::system::Controls::settings_output_epoch();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let epoch = 0;
        let first = PhysicalOutput {
            target: SettingsAudioTarget {
                server: SettingsAudioServer { cookie: 7, socket_device: 9, socket_inode: 11 },
                kind: SettingsAudioKind::Output, index: 5, serial: 50, name: "same-output".into(),
            },
            port: Some("speaker".into()), epoch,
            lease: Arc::new(AtomicBool::new(true)), sampled_at: at,
        };
        let now = at + Duration::from_millis(20);
        let refresh = PhysicalOutput { sampled_at: now, ..first.clone() };
        let replacement = PhysicalOutput {
            lease: Arc::new(AtomicBool::new(true)), ..refresh.clone()
        };
        let actual = Observed {
            failure: Some(MonoFailure::Cleanup), input_epoch: 4, ..Observed::default()
        };

        for (live, same_authority) in [(&refresh, true), (&replacement, false)] {
            let ctx = egui::Context::default();
            let pos = egui::pos2(100.0, 90.0);
            let pointer = |pressed| Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let mut fence = EdgeFence::default();
            let draw = |fence: &mut EdgeFence, output: Option<&PhysicalOutput>, now, events| {
                let known = fence.observe_output(actual, output, now);
                let mut shown = None;
                let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    let visit = known.then(|| Visit::for_frame(ctx, 1, 2));
                    shown = fence.present_frame(visit, actual, ctx).0;
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
                (shown, description(actual, true, known))
            };
            draw(&mut fence, Some(&first), at, vec![]);
            let held = draw(&mut fence, Some(&first), at,
                vec![Event::PointerMoved(pos), pointer(true)]).0.unwrap();
            assert!(!held.blocked);

            // Only the authority object changes; even both samples still being
            // individually current cannot make a different lease the held one.
            assert!(first.current(now) && live.current(now));
            assert_eq!(fence.output_current(actual, Some(live), now), same_authority);
            let release = draw(&mut fence, Some(live), now, vec![pointer(false)]).0.unwrap();
            assert!(!release.actual.enabled && !release.actual.pending);
            assert_eq!(release.blocked, !same_authority);
            assert_eq!(fence.accept(held, actual, true), None);
            assert_eq!(fence.accept(release, actual, true), same_authority.then_some(true));
            assert_eq!(fence.accept(release, actual, true), None);

            if !same_authority {
                // A missing discovery result cannot report the retired setting
                // as confirmed or offer an activatable retry. Returning with
                // the new authority needs its own independent press/release.
                let missing = draw(&mut fence, None, now, vec![]);
                assert!(missing.0.is_none());
                assert!(missing.1.contains(t!("Unavailable")));
                assert!(!missing.1.contains(t!("Try again")));
                let returned = draw(&mut fence, Some(live), now, vec![]);
                assert!(returned.0.unwrap().blocked);
                assert!(returned.1.contains(t!("Readback unavailable")) && returned.1.contains(t!("Try again")));
                let down = draw(&mut fence, Some(live), now, vec![pointer(true)]).0.unwrap();
                assert!(!down.blocked);
                let up = draw(&mut fence, Some(live), now, vec![pointer(false)]).0.unwrap();
                assert!(fence.output_current(actual, Some(live), now));
                assert_eq!(fence.accept(up, actual, true), Some(true));
                assert_eq!(fence.accept(up, actual, true), None);
                live.lease.store(false, Ordering::Release);
                assert!(!fence.output_current(actual, Some(live), now));
            }
        }
    }

    #[test]
    fn w53_m48v_mono_same_output_refresh_after_receipt_gap_retires_held_input() {
        use std::sync::{Arc, atomic::AtomicBool};
        use std::time::{Duration, Instant};
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        use egui::{Event, Modifiers, PointerButton};

        let start = Instant::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let epoch = crate::bigpicture::system::Controls::settings_output_epoch();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let epoch = 0;
        let first = PhysicalOutput {
            target: SettingsAudioTarget {
                server: SettingsAudioServer { cookie: 7, socket_device: 9, socket_inode: 11 },
                kind: SettingsAudioKind::Output, index: 5, serial: 50, name: "same-output".into(),
            },
            port: Some("speaker".into()), epoch,
            lease: Arc::new(AtomicBool::new(true)), sampled_at: start,
        };
        let retry = Observed {
            failure: Some(MonoFailure::Readback), input_epoch: 9, ..Observed::default()
        };
        // Only the observation age changes; no visible unavailable frame occurs.
        // In particular an equal target and even the same lease are insufficient.
        for (age_ms, admitted) in [(5999, true), (6000, false)] {
            let ctx = egui::Context::default();
            let pos = egui::pos2(100.0, 90.0);
            let pointer = |pressed| Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let mut fence = EdgeFence::default();
            let draw = |fence: &mut EdgeFence, output: &PhysicalOutput, now, events| {
                assert!(fence.observe_output(retry, Some(output), now));
                let mut shown = None;
                let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                    let visit = Visit::for_frame(ui.ctx(), 1, 2);
                    shown = fence.present_frame(Some(visit), retry, ui.ctx()).0;
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
                shown.unwrap()
            };

            draw(&mut fence, &first, start, vec![]);
            let held = draw(&mut fence, &first, start, vec![Event::PointerMoved(pos), pointer(true)]);
            assert!(!held.blocked);

            let now = start + Duration::from_millis(age_ms);
            let refreshed = PhysicalOutput { sampled_at: now, ..first.clone() };
            // Check the release closure before a repaint can replace the presentation.
            assert_eq!(fence.output_current(retry, Some(&refreshed), now), admitted);
            let up = draw(&mut fence, &refreshed, now, vec![pointer(false)]);
            assert!(!up.actual.enabled && !up.actual.pending);
            assert_eq!(up.blocked, !admitted);
            assert_eq!(fence.accept(up, retry, true), admitted.then_some(true));
            assert_eq!(fence.accept(up, retry, true), None);

            if !admitted {
                draw(&mut fence, &refreshed, now, vec![]);
                let down = draw(&mut fence, &refreshed, now, vec![pointer(true)]);
                assert!(!down.blocked);
                let fresh = draw(&mut fence, &refreshed, now, vec![pointer(false)]);
                assert!(fence.output_current(retry, Some(&refreshed), now));
                assert_eq!(fence.accept(fresh, retry, true), Some(true));
                assert_eq!(fence.accept(fresh, retry, true), None);
            }
        }
    }

    #[test]
    fn m46a_mono_unknown_readback_back_and_replug_require_fresh_activation() {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        use std::time::{Duration, Instant};
        use crate::bigpicture::system::audio_mixer::{SettingsAudioKind, SettingsAudioServer, SettingsAudioTarget};
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let now = Instant::now();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let epoch = crate::bigpicture::system::Controls::settings_output_epoch();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let epoch = 0;
        let old = PhysicalOutput {
            target: SettingsAudioTarget {
                server: SettingsAudioServer { cookie: 7, socket_device: 9, socket_inode: 11 },
                kind: SettingsAudioKind::Output, index: 3, serial: 21, name: "same-sink".into(),
            },
            port: Some("headset".into()), epoch, lease: Arc::new(AtomicBool::new(true)),
            sampled_at: now,
        };
        let recovered = PhysicalOutput {
            target: SettingsAudioTarget { serial: 22, ..old.target.clone() },
            lease: Arc::new(AtomicBool::new(true)), ..old.clone()
        };
        let ctx = egui::Context::default();
        let mut gate = EdgeFence::default();
        let pos = egui::pos2(100.0, 90.0);
        let pointer = |pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let touch = |id, phase| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
        };
        let draw = |gate: &mut EdgeFence, page: Option<u64>, actual: Observed,
                    output: Option<&PhysicalOutput>, events: Vec<Event>| {
            let known = gate.observe_output(actual, output, now);
            let mut shown = None;
            let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                let visit = page.filter(|_| known).map(|page| Visit::for_frame(ctx, page, page));
                shown = gate.present_frame(visit, actual, ctx).0;
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
            (shown, description(actual, true, page.is_some() && known))
        };
        let off = Observed::default();
        draw(&mut gate, Some(1), off, Some(&old), vec![]);
        let held = draw(&mut gate, Some(1), off, Some(&old),
            vec![Event::PointerMoved(pos), touch(1, TouchPhase::Start), pointer(true)]).0.unwrap();
        assert!(!held.blocked);
        old.lease.store(false, Ordering::Release);
        // The old route vanishes before the upstream readback supplies a new one.
        let unavailable = draw(&mut gate, Some(1), off, Some(&old), vec![]);
        assert!(unavailable.0.is_none() && unavailable.1.contains(t!("Unavailable")));
        assert!(!gate.output_current(off, Some(&recovered), now));
        assert_eq!(gate.accept(held, off, true), None);

        // B/Back retires the visit while the contact is still down. The native
        // cancel and late primary-up must not become a tap on the replacement.
        let lost = Observed { input_epoch: 1, failure: Some(MonoFailure::Readback), ..off };
        assert!(draw(&mut gate, None, lost, None, vec![]).0.is_none());
        let (late, retry) = draw(&mut gate, Some(2), lost, Some(&recovered),
            vec![touch(1, TouchPhase::Cancel), pointer(false)]);
        let late = late.unwrap();
        assert!(!late.actual.enabled && late.blocked);
        assert!(retry.contains(t!("Readback unavailable")) && retry.contains(t!("Try again")));
        assert_eq!(gate.accept(late, lost, true), None);

        draw(&mut gate, Some(2), lost, Some(&recovered), vec![]);
        let next_down = draw(&mut gate, Some(2), lost, Some(&recovered),
            vec![Event::PointerMoved(pos), touch(2, TouchPhase::Start), pointer(true)]).0.unwrap();
        assert!(!next_down.blocked);
        let next_up = draw(&mut gate, Some(2), lost, Some(&recovered),
            vec![touch(2, TouchPhase::End), pointer(false)]).0.unwrap();
        assert!(gate.output_current(lost, Some(&recovered), now));
        assert_eq!(gate.accept(next_up, lost, true), Some(true));
        assert_eq!(gate.accept(next_up, lost, true), None); // duplicate dispatch
        let pending = Observed { pending: true, input_epoch: 2, ..off };
        let (busy, pending_copy) = draw(&mut gate, Some(2), pending, None, vec![]);
        let busy = busy.unwrap();
        assert!(!busy.actual.enabled && busy.blocked);
        assert!(pending_copy.contains(t!("Pending")));
        assert_eq!(readback_repaint(pending), Some(Duration::from_millis(100)));
        assert_eq!(gate.accept(next_up, pending, true), None);
        let on = Observed { enabled: true, input_epoch: 2, ..off };
        let transition = draw(&mut gate, Some(2), on, None, vec![]).0.unwrap();
        assert!(transition.actual.enabled && transition.blocked);
        let stable = draw(&mut gate, Some(2), on, None, vec![]).0.unwrap();
        assert!(stable.actual.enabled && !stable.blocked);
        assert_eq!(readback_repaint(on), Some(Duration::from_millis(400)));
    }

    #[test]
    fn w53_mono_cleanup_retry_requires_a_fresh_admitted_edge() {
        let pending = Observed { pending: true, input_epoch: 1, ..Default::default() };
        let failed = Observed { failure: Some(MonoFailure::Cleanup), input_epoch: 2,
            ..Default::default() };
        let copy = description(failed, true, true);
        assert!(copy.contains(t!("Readback unavailable")) && copy.contains(t!("Try again")));
        for text in [description(pending, true, true), description(failed, false, true),
            description(failed, true, false)] {
            assert!(!text.contains(t!("Try again")));
        }
        let mut edge = EdgeFence::default();
        let pressed = edge.present(Some(visit()), 1, pending, true, true).unwrap();
        let released = edge.present(Some(visit()), 2, failed, false, true).unwrap();
        assert_eq!(edge.accept(pressed, failed, true), None);
        assert_eq!(edge.accept(released, failed, true), None);
        edge.present(Some(visit()), 3, failed, false, false);
        let fresh_press = edge.present(Some(visit()), 4, failed, true, true).unwrap();
        assert!(!fresh_press.blocked);
        let fresh = edge.present(Some(visit()), 5, failed, false, true).unwrap();
        assert_eq!(edge.accept(fresh_press, failed, true), None);
        assert_eq!(edge.accept(fresh, failed, false), None);
        assert_eq!(edge.accept(fresh, pending, true), None);
        assert_eq!(edge.accept(fresh, failed, true), Some(true));
        assert_eq!(edge.accept(fresh, failed, true), None);
    }

    #[test]
    fn w52_m28j_scaled_mono_release_never_retargets_a_new_output() {
        fn frame(ctx: &egui::Context, gate: &mut EdgeFence, observed: Observed,
            scale: f32, width: f32, pressed: Option<bool>) -> Presented
        {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 450.0))),
                ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            if let Some(pressed) = pressed {
                let pos = egui::pos2(width * 0.8, 160.0);
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE });
            }
            let mut shown = None;
            let mut out = ctx.run_ui(raw, |ui| {
                let ctx = ui.ctx();
                shown = gate.present_frame(Some(Visit::for_frame(ctx, 7, 11)), observed, ctx).0;
            });
            crate::test_textures::finish_frame(ctx, &mut out);
            shown.unwrap()
        }
        // Keep the old confirmed receipt through the release itself: the
        // worker can publish its failed readback one UI frame later.
        for (start, end, width) in [(1.0,1.5,800.0), (2.0,1.0,800.0), (1.5,1.5,640.0)] {
            let ctx = egui::Context::default();
            let mut gate = EdgeFence::default();
            let on = Observed { enabled: true, input_epoch: 1, ..Default::default() };
            frame(&ctx,&mut gate,on,start,800.0,None);
            let held = frame(&ctx,&mut gate,on,start,800.0,Some(true));
            assert!(!held.blocked);
            let released = frame(&ctx,&mut gate,on,end,width,Some(false));
            assert_ne!(held.visit, released.visit);
            assert!(released.blocked);
            assert_eq!(gate.accept(held,on,true), None);
            assert_eq!(gate.accept(released,on,true), None);
            let pending = Observed { pending:true, input_epoch:2, ..Default::default() };
            let torn = frame(&ctx,&mut gate,pending,end,width,None);
            assert!(!torn.actual.enabled && torn.blocked);
            let off = Observed { pending:false, failure:Some(MonoFailure::Readback), ..pending };
            let changed = frame(&ctx,&mut gate,off,end,width,None);
            assert!(changed.blocked && !changed.actual.enabled);
            let fresh = frame(&ctx,&mut gate,off,end,width,None);
            assert_eq!(gate.accept(fresh,off,true), Some(true)); // fresh explicit retry only
        }
    }

    #[test]
    fn w50_mono_audio_real_receipt_pending_failure_and_retry() {
        let mut gate = EdgeFence::default();
        let off = Observed::default();
        let first = gate.present(Some(visit()), 1, off, false, false).unwrap();
        assert_eq!(gate.accept(first, off, true), None);
        let ready = gate.present(Some(visit()), 2, off, false, false).unwrap();
        assert_eq!(gate.accept(ready, off, true), Some(true));
        assert_eq!(gate.accept(ready, off, true), None);
        let pending = Observed { pending: true, ..off };
        let busy = gate.present(Some(visit()), 3, pending, false, false).unwrap();
        assert!(!busy.actual.enabled);
        assert_eq!(gate.accept(busy, pending, true), None);
        let failed = Observed { failure: Some(MonoFailure::Activation), ..off };
        let transition = gate.present(Some(visit()), 4, failed, false, false).unwrap();
        assert_eq!(gate.accept(transition, failed, true), None);
        let retry = gate.present(Some(visit()), 5, failed, false, false).unwrap();
        assert_eq!(gate.accept(retry, failed, true), Some(true));
        let on = Observed { enabled: true, ..off };
        gate.present(Some(visit()), 6, on, false, false);
        let confirmed = gate.present(Some(visit()), 7, on, false, false).unwrap();
        assert!(confirmed.actual.enabled);
        assert_eq!(gate.accept(confirmed, on, true), Some(false));
        let disabling = Observed { pending: true, ..on };
        let pending_off = gate.present(Some(visit()), 8, disabling, false, false).unwrap();
        assert!(pending_off.actual.enabled);
        assert_eq!(gate.accept(pending_off, disabling, true), None);
    }

    #[test]
    fn w52_m24t_headset_failure_retires_old_ui_and_requires_fresh_retry() {
        let mut gate = EdgeFence::default();
        let on = Observed { enabled: true, input_epoch: 2, ..Default::default() };
        gate.present(Some(visit()),1,on,false,false);
        let before = gate.present(Some(visit()),2,on,true,true).unwrap();
        let withdrawing = Observed { pending: true, input_epoch: 3, ..Default::default() };
        let gone = gate.present(Some(visit()),3,withdrawing,true,false).unwrap();
        assert!(!gone.actual.enabled && gone.blocked);
        assert_eq!(gate.accept(before,withdrawing,true),None);
        let failed = Observed { failure: Some(MonoFailure::Readback), input_epoch: 3, ..Default::default() };
        let release = gate.present(Some(visit()),4,failed,false,true).unwrap();
        assert!(release.blocked);
        assert_eq!(gate.accept(release,failed,true),None);
        assert!(description(failed,true,true).contains(t!("Try again")));
        gate.present(Some(visit()),5,failed,false,false);
        let fresh = gate.present(Some(visit()),6,failed,false,false).unwrap();
        assert_eq!(gate.accept(fresh,failed,true),Some(true));
        assert_eq!(gate.accept(fresh,failed,true),None);
    }

    #[test]
    fn w52_mono_audio_background_return_reads_current_receipt_without_toggling() {
        let mut gate = EdgeFence::default();
        let on = Observed { enabled: true, input_epoch: 4, ..Default::default() };
        let returned = Visit { visit: 2, opened: 3, ..visit() };
        gate.present(Some(visit()), 1, on, false, false);
        let shown = gate.present(Some(visit()), 2, on, true, true).unwrap();
        assert!(!shown.blocked);
        assert!(gate.present(None, 3, on, true, false).is_none());
        let pending = Observed { pending: true, input_epoch: 5, ..Default::default() };
        assert!(gate.present(None, 4, pending, true, false).is_none());
        let stale_off = gate.present(Some(returned), 5, pending, false, true).unwrap();
        assert_eq!(gate.accept(shown, pending, true), None);
        assert_eq!(gate.accept(stale_off, pending, true), None);
        let recovered = Observed { enabled: true, input_epoch: 5, ..Default::default() };
        let transition = gate.present(Some(returned), 6, recovered, false, false).unwrap();
        assert_eq!(gate.accept(transition, recovered, true), None);
        let current = gate.present(Some(returned), 7, recovered, false, false).unwrap();
        assert_eq!(gate.accept(current, recovered, true), Some(false));
        assert_eq!(gate.accept(current, recovered, true), None);
    }

    #[test]
    fn w50_mono_audio_stale_scope_touch_release_and_mixed_edges_rejected() {
        let mut gate = EdgeFence::default();
        let off = Observed::default();
        gate.present(Some(visit()), 10, off, false, false);
        let pressed = gate.present(Some(visit()), 11, off, true, true).unwrap();
        assert!(!pressed.blocked);
        let actual = Observed { enabled: true, ..off };
        let change = gate.present(Some(visit()), 12, actual, true, false).unwrap();
        assert!(change.blocked);
        assert_eq!(gate.accept(pressed, actual, true), None);
        let same_frame = gate.present(Some(visit()), 12, actual, true, false).unwrap();
        assert!(same_frame.blocked);
        let release = gate.present(Some(visit()), 13, actual, false, true).unwrap();
        assert!(release.blocked);
        assert_eq!(gate.accept(release, actual, true), None);
        let stable = gate.present(Some(visit()), 14, actual, false, false).unwrap();
        assert_eq!(gate.accept(stable, actual, false), None);
        assert_eq!(gate.accept(stable, off, true), None);
        let changed_visit = Visit { visit: 99, ..visit() };
        let reentered = gate.present(Some(changed_visit), 15, actual, false, false).unwrap();
        assert_eq!(gate.accept(stable, actual, true), None);
        assert_eq!(gate.accept(reentered, actual, true), None);
        let fresh = gate.present(Some(changed_visit), 16, actual, false, false).unwrap();
        assert_eq!(gate.accept(fresh, actual, true), Some(false));
    }

    #[test]
    fn w52_m27l_mono_route_handoff_clears_old_on_and_recovers_interactivity() {
        let mut gate = EdgeFence::default();
        let route_a_on = Observed { enabled: true, input_epoch: 10, ..Default::default() };
        gate.present(Some(visit()), 1, route_a_on, false, false);
        let stale_a = gate.present(Some(visit()), 2, route_a_on, false, false).unwrap();
        assert!(!stale_a.blocked);

        // Route cutover / reconnect withdraws the old On receipt into pending.
        let retiring = Observed { pending: true, input_epoch: 11, ..Default::default() };
        let busy = gate.present(Some(visit()), 3, retiring, false, false).unwrap();
        assert!(!busy.actual.enabled && busy.blocked);
        assert_eq!(gate.accept(stale_a, retiring, true), None);

        // Teardown completes on the newly available route: first frame blocks
        // accidental carry-over, immediate next frame recovers interactivity.
        let available = Observed {
            enabled: false,
            pending: false,
            failure: Some(MonoFailure::Readback),
            input_epoch: 11,
        };
        let transition = gate.present(Some(visit()), 4, available, false, false).unwrap();
        assert!(!transition.actual.enabled && transition.blocked);
        assert_eq!(gate.accept(stale_a, available, true), None);
        assert_eq!(gate.accept(transition, available, true), None);

        let interactive = gate.present(Some(visit()), 5, available, false, false).unwrap();
        assert!(!interactive.actual.enabled && !interactive.blocked);
        assert_eq!(gate.accept(stale_a, available, true), None);
        assert_eq!(gate.accept(interactive, available, true), Some(true));
        assert_eq!(gate.accept(interactive, available, true), None);
    }
}

#[cfg(test)]
#[test]
fn w52_mono_visible_confirmed_switch_repaints_and_rejects_equal_looking_new_route() {
    use std::time::Duration;
    let on = Observed { enabled: true, input_epoch: 7, ..Default::default() };
    let replacement = Observed { input_epoch: 8, ..on };
    let off = Observed::default();
    assert_eq!(readback_repaint(on), Some(Duration::from_millis(400)));
    assert_eq!(readback_repaint(Observed { pending: true, ..off }), Some(Duration::from_millis(100)));
    assert_eq!(readback_repaint(off), None);
    let mut gate = EdgeFence::default();
    let visit = Visit { viewport: egui::ViewportId::ROOT, visit: 1, opened: 2, layout: [0; 5] };
    gate.present(Some(visit), 1, on, false, false);
    let old = gate.present(Some(visit), 2, on, true, true).unwrap();
    assert_eq!(gate.accept(old, replacement, true), None);
    let release = gate.present(Some(visit), 3, replacement, false, true).unwrap();
    assert_eq!(gate.accept(release, replacement, true), None);
    gate.present(Some(visit), 4, replacement, false, false);
    let new = gate.present(Some(visit), 5, replacement, false, false).unwrap();
    assert_eq!(gate.accept(new, replacement, true), Some(false));
}
