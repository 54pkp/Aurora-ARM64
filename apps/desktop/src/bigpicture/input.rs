//! Controller and keyboard input for Big Picture, turned into the same few
//! presses: a direction, A (select), B (back), X, Y, LB/RB (tabs), Start
//! (menu), Guide and Quick Access (Guide + A).
//!
//! Controllers come from Aurora's single unified SDL3 host reader in
//! `client::pads` on both Windows and Linux (no `gilrs` split-brain).

use client::LauncherPadFrame;
use client::pads::chords::{
    DEFAULT_FORCE_CLOSE_HOLD_MS, DEFAULT_REPEAT_INTERVAL_MS, GamepadButton,
    GuideChordRecognizer,
};
use egui::{Key, Modifiers};
pub(crate) mod menu_chords;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::focus::Dir;

/// Stop held PTT on a lost root focus or retired session. The key edge
/// acquisition itself belongs to J5, using only real Aurora root events.
pub(crate) fn reset_voice_ptt() {
    #[cfg(target_os = "linux")]
    client::voice::ptt::reset();
}

/// Disarm only the controller projection when root authority closes without a paint.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn retire_voice_pad_projection() {
    pad_voice::arm(None);
}

/// Retire both input generations on a real authority/surface boundary. The
/// ROOT adapter retains its observed physical press history across this epoch,
/// and the pad adapter must drain and obtain a new neutral sample. No consent
/// is granted, and no historical edge is replayed.
pub(crate) fn revoke_voice_input(_ctx: &egui::Context) {
    revoke_voice_input_routes();
}

// Navigation has no egui context; the same exact two routes must still
// retire immediately, retaining their normal physical-neutral fences.
pub(super) fn retire_voice_visit(previous: &mut bool, next: bool) {
    if voice_navigation_boundary(previous, next) {
        revoke_voice_input_routes();
    }
}

fn voice_navigation_boundary(previous: &mut bool, next: bool) -> bool {
    let old = std::mem::replace(previous, next);
    old || next
}

fn revoke_voice_input_routes() {
    #[cfg(target_os = "linux")]
    retire_voice_input_routes(reset_voice_ptt, || {
        #[cfg(target_arch = "aarch64")]
        pad_voice::arm(None);
    });
}

#[cfg(any(test, target_os = "linux"))]
fn retire_voice_input_routes(reset_epochs: impl FnOnce(), retire_pad_projection: impl FnOnce()) {
    reset_epochs();
    retire_pad_projection();
}

#[cfg(test)]
#[test]
fn m26u_voice_navigation_boundary_retires_only_voice_visits() {
    let mut previous = false;
    assert!(!voice_navigation_boundary(&mut previous, false));
    assert!(voice_navigation_boundary(&mut previous, true));
    assert!(previous);
    assert!(voice_navigation_boundary(&mut previous, true)); // a fresh voice visit
    assert!(voice_navigation_boundary(&mut previous, false)); // exit
    assert!(!previous);
    assert!(!voice_navigation_boundary(&mut previous, false));
}

#[cfg(test)]
#[test]
fn w28_revoke_voice_input_retires_both_projections_in_order() {
    // No real key/engine/SDL call: verify the production dispatch sequence.
    let seen = std::cell::RefCell::new(Vec::new());
    retire_voice_input_routes(|| seen.borrow_mut().push("epochs"),
        || seen.borrow_mut().push("pad projection"));
    assert_eq!(seen.into_inner(), vec!["epochs", "pad projection"]);
}

pub(super) fn voice_focus_guard(raw: &egui::RawInput) {
    // SteamApp owns the native root edge and its root-only revocation.
    // Launcher focus loss retires this pad projection, not the root lease.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if raw.viewport_id == egui::ViewportId::ROOT
            && (!raw.focused
                || raw.viewports.get(&egui::ViewportId::ROOT).is_some_and(|v| {
                    v.close_requested() || v.focused == Some(false) || v.minimized == Some(true)
                })
                || raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
        {
            pad_voice::arm(None);
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = raw;
}

/// One physical owner at a time; keyboard/mouse are never inferred here. A
/// membership change (including equal-count reorder) is not a release+press.
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
#[derive(Clone, Copy)]
struct PadVoiceSource<Stamp = client::pads::FallbackQuickTestStamp> {
    id: u32,
    fallback: Option<Stamp>,
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl<Stamp: Copy> PadVoiceSource<Stamp> {
    fn same_source(self, other: Self, same_incarnation: impl Fn(Stamp, Stamp) -> bool) -> bool {
        self.id == other.id && match (self.fallback, other.fallback) {
            (Some(a), Some(b)) => same_incarnation(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl PadVoiceSource {
    fn sample(pad: &client::LauncherPadSample) -> Self {
        Self { id: pad.id, fallback: pad.fallback_quicktest }
    }

    fn same_launcher_source(self, other: Self) -> bool {
        self.same_source(other, client::pads::FallbackQuickTestStamp::same_source)
    }
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
struct PadVoiceEdges<Stamp = client::pads::FallbackQuickTestStamp> {
    sources: Vec<PadVoiceSource<Stamp>>, owner: Option<PadVoiceSource<Stamp>>, neutral: bool, initialized: bool,
}
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl<Stamp> Default for PadVoiceEdges<Stamp> {
    fn default() -> Self {
        Self { sources: Vec::new(), owner: None, neutral: false, initialized: false }
    }
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl PadVoiceEdges {
    fn update(&mut self, pads: &[client::LauncherPadSample], connected: usize, bit: u16) -> bool {
        self.update_observed(pads, connected, bit, PadVoiceSource::sample, client::pads::FallbackQuickTestStamp::same_source)
    }
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl<Stamp: Copy> PadVoiceEdges<Stamp> {
    fn update_observed(&mut self, pads: &[client::LauncherPadSample], connected: usize, bit: u16,
        source: impl Fn(&client::LauncherPadSample) -> PadVoiceSource<Stamp>,
        same_incarnation: impl Fn(Stamp, Stamp) -> bool,
    ) -> bool {
        // A synthetic zero release after disconnect cannot authorize a new press.
        let valid=connected!=0 && connected==pads.len() && pads.iter().enumerate()
            .all(|(i,p)| !pads[..i].iter().any(|other| other.id==p.id));
        if !valid { *self=Self::default(); return false; }
        // The native fallback can reuse a numeric launcher ID. A new
        // physical source must not keep an old PTT hold or its neutral proof.
        let changed = !self.initialized || self.sources.len() != pads.len()
            || !self.sources.iter().copied().zip(pads.iter().map(&source))
                .all(|(previous, current)| previous.same_source(current, &same_incarnation));
        if changed {
            self.sources.clear();
            self.sources.extend(pads.iter().map(&source));
            self.owner = None;
            self.neutral = false;
            self.initialized = true;
        }
        let mut down=pads.iter().filter(|p|p.buttons & bit !=0);
        let first=down.next();
        if first.is_none() { self.neutral=true; self.owner=None; return false; }
        if down.next().is_some() || pads.iter().any(|p|p.misc || p.buttons & (BTN_GUIDE|BTN_START|BTN_BACK|BTN_A|BTN_B|BTN_X|BTN_Y|BTN_LB|BTN_RB|BTN_DPAD_UP|BTN_DPAD_DOWN|BTN_DPAD_LEFT|BTN_DPAD_RIGHT)!=0) {
            self.neutral=false; self.owner=None; return false;
        }
        let source = source(first.unwrap());
        if self.owner.is_some_and(|owner| owner.same_source(source, &same_incarnation)) { return true; }
        self.owner = self.neutral.then_some(source);
        self.neutral = false;
        self.owner.is_some()
    }
}

// A modal transition retires the voice lease, not the physical hold that
// was already consumed. Hide only that button from downstream navigation.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn mask_consumed_voice_buttons(consumed: &mut Vec<(PadVoiceSource, u16)>, pads: &mut [client::LauncherPadSample]) {
    consumed.retain(|&(source, bit)| pads.iter().any(|pad| {
        source.id == pad.id && pad.buttons & bit != 0
            && (pad.fallback_quicktest.is_none() || source.same_launcher_source(PadVoiceSource::sample(pad)))
    }));
    for &(source, bit) in consumed.iter() {
        if let Some(pad) = pads.iter_mut().find(|pad| pad.id == source.id) { pad.buttons &= !bit; }
    }
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
mod pad_voice {
    use super::*;
    use model::voice::CallTarget;
    use client::voice::ptt;
    #[derive(Clone,Copy,PartialEq,Eq)]
    pub(super) struct Scope(ptt::PadCall,&'static str,u16,u64);
    pub(super) fn scope(state:&client::State)->Option<Scope> {
        let grant=super::live_ptt_call(state)?;
        let c=grant.call;
        let s=c.session;
        // The voice actor/Engine still require their own positive per-call mic
        // grant. Neither a button nor this projection calls SetMuted/grant.
        let (key,bit)=match state.voice_settings.push_to_talk_key.as_str() {
            "PadL3"=>("PadL3",BTN_LSTICK),"PadR3"=>("PadR3",BTN_RSTICK),_=>return None,
        }; let target=match c.target{CallTarget::Friend(id)=>ptt::PadTarget::Friend(id),
            CallTarget::Room{group,room}=>ptt::PadTarget::Room{group,room}};
        Some(Scope(ptt::PadCall{owner:s.account,epoch:s.epoch,generation:c.generation,target},key,bit,grant.capture_revision))
    }
    #[derive(Default)]
    struct Route { scope:Option<Scope>, drained:Option<u64>, edges:PadVoiceEdges, consumed:Vec<(PadVoiceSource,u16)> }
    static ROUTE:std::sync::LazyLock<std::sync::Mutex<Route>>=std::sync::LazyLock::new(Default::default);
    static NEEDS_LEVELS:AtomicBool=AtomicBool::new(false);
    pub(super) fn observing()->bool {NEEDS_LEVELS.load(Ordering::Acquire)}
    pub(super) struct ReaderGuard;
    impl Drop for ReaderGuard {
        fn drop(&mut self){arm(None);}
    }
    pub(super) fn arm(s:Option<Scope>){
        if s.is_none() && !observing(){return;}
        let mut r=ROUTE.lock().unwrap_or_else(|p|p.into_inner());
        if s!=r.scope { ptt::retire_pad(); r.scope=s; r.drained=None; r.edges=PadVoiceEdges::default(); }
        NEEDS_LEVELS.store(r.scope.is_some() || !r.consumed.is_empty(),Ordering::Release);
    }
    // Called only when the single SDL reader actually observes an empty input
    // queue, with the epoch captured BEFORE try_recv. A producer already
    // sampling during that boundary may still deliver one old sample; the
    // first sample only establishes baseline. A later real neutral->down is
    // required. Sleep stamps and focus generations remain separate.
    pub(super) fn drained(before:u64){
        let mut r=ROUTE.lock().unwrap_or_else(|p|p.into_inner());
        if r.scope.is_some() && ptt::pad_generation()==before && r.drained!=Some(before){
            r.edges=PadVoiceEdges::default();r.drained=Some(before);
        }
    }
    pub(super) fn sample(frame:&mut LauncherPadFrame,active:bool){
        if !observing() {return;}
        if !active {arm(None);}
        let mut r=ROUTE.lock().unwrap_or_else(|p|p.into_inner());
        if let Some(Scope(call,key,bit,_capture_revision))=r.scope
            && let Some(epoch)=r.drained.filter(|e|*e==ptt::pad_generation()) {
            let down=r.edges.update(&frame.pads,frame.connected,bit);
            if ptt::publish_pad(epoch,call,key,down) && down && let Some(owner)=r.edges.owner {
                if !r.consumed.iter().any(|&(source, consumed)| consumed == bit && source.same_launcher_source(owner)) {
                    r.consumed.push((owner, bit));
                }
            }
        }
        mask_consumed_voice_buttons(&mut r.consumed, &mut frame.pads);
        NEEDS_LEVELS.store(r.scope.is_some() || !r.consumed.is_empty(),Ordering::Release);
    }
}

// Both physical adapters use this same authorization projection. The actor's
// false-muted state is a positive exact-call grant; capture readback gives its
// current revocation generation (zero is a valid first provider ticket).
// An old no-mic fault remains visible until the actual opened-stream receipt.
// It cannot forbid the first fresh PTT edge after a *new* explicit grant,
// otherwise that receipt can never arrive. This is not a capture permit.
#[cfg(any(test,target_os="linux"))]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) struct PttCallScope {
    pub(crate) call: model::voice::VoiceCallScope,
    pub(crate) capture_revision: u64,
}

#[cfg(any(test,target_os="linux"))]
pub(crate) fn live_ptt_call(state:&client::State) -> Option<PttCallScope> {
    use model::voice::CallPhase;
    let settings = &state.voice_settings;
    if state.phase != client::state::Phase::LoggedIn || !state.online()
        || state.account == "demo" || !settings.push_to_talk || state.steam_id == 0
        || !(client::voice::ptt::root_assignable(&settings.push_to_talk_key)
            || client::voice::ptt::PAD_KEYS.contains(&settings.push_to_talk_key.as_str()))
    { return None; }
    let session = state.voice_session_scope.filter(|s| s.account == state.steam_id && s.epoch != 0)?;
    let call = state.voice.call.as_ref()?;
    let scope = state.voice_call_scope.filter(|c| c.session == session && c.generation != 0
        && c.target == call.target && call.phase == CallPhase::InCall && !call.muted)?;
    if settings.readback.session != Some(session) || settings.readback.input_device.pending.is_some() {
        return None;
    }
    let (capture_call, capture_revision) = settings.readback.capture?;
    (capture_call == scope).then_some(PttCallScope { call: scope, capture_revision })
}

// Capture authority, selection and bindings are independent of a route's
// diagnostic text. Snapshot around each actual client event before applying
// it so a new fault, permission change or other identity boundary retires both
// physical routes immediately, even if no fresh frame/input has arrived.
#[cfg(any(test,target_os="linux"))]
#[derive(Debug,PartialEq,Eq)]
struct PttIdentity {
    owner: model::SteamId,
    online: bool,
    logged_in: bool,
    demo: bool,
    session: Option<model::voice::VoiceSessionScope>,
    call_scope: Option<model::voice::VoiceCallScope>,
    call: Option<(model::voice::CallTarget, model::voice::CallPhase, bool)>,
    ptt: bool,
    key: String,
    readback_session: Option<model::voice::VoiceSessionScope>,
    capture: Option<(model::voice::VoiceCallScope,u64)>,
    selection: Option<String>,
    input_pending: Option<model::voice::VoiceSettingsTicket>,
}

#[cfg(any(test,target_os="linux"))]
pub(crate) struct VoicePttFence {
    identity: PttIdentity,
    fault: Option<String>,
    eligible: Option<PttCallScope>,
    verified: bool,
}

#[cfg(any(test,target_os="linux"))]
impl VoicePttFence {
    pub(crate) fn observe(state:&client::State) -> Self {
        let settings = &state.voice_settings;
        let eligible = live_ptt_call(state);
        let verified = eligible.is_some_and(|scope| settings.readback.input_device.verified_route
            .as_ref().is_some_and(|(call,id)| *call == scope.call && !id.is_empty()
                && settings.input.as_ref().is_none_or(|selected| selected == id)));
        Self {
            identity: PttIdentity {
                owner: state.steam_id, online: state.online(),
                logged_in: state.phase == client::state::Phase::LoggedIn, demo: state.account == "demo",
                session: state.voice_session_scope, call_scope: state.voice_call_scope,
                call: state.voice.call.as_ref().map(|c| (c.target,c.phase,c.muted)),
                ptt: settings.push_to_talk, key: settings.push_to_talk_key.clone(),
                readback_session: settings.readback.session, capture: settings.readback.capture,
                selection: settings.input.clone(),
                input_pending: settings.readback.input_device.pending.as_ref().map(|(ticket,_)| *ticket),
            },
            fault: state.voice.call.as_ref().and_then(|c| c.mic_problem.clone()),
            eligible, verified,
        }
    }

    pub(crate) fn retires(&self, next:&Self) -> bool {
        if self.identity != next.identity { return true; }
        if self.fault == next.fault { return false; }
        // W27 publishes the exact opened route first, then clears the old
        // fault in Call state. Do not cut the very hold that opened it.
        // A fault clear without same-grant provider proof is not this event.
        !(self.fault.is_some() && next.fault.is_none() && self.eligible.is_some()
            && self.eligible == next.eligible && next.verified)
    }
}

#[cfg(any(test,target_os="linux"))]
fn root_key_name(key:Key)->String {
    match key {
        Key::Backtick=>"Backquote".into(),
        Key::Num0=>"0".into(), Key::Num1=>"1".into(), Key::Num2=>"2".into(),
        Key::Num3=>"3".into(), Key::Num4=>"4".into(), Key::Num5=>"5".into(),
        Key::Num6=>"6".into(), Key::Num7=>"7".into(), Key::Num8=>"8".into(), Key::Num9=>"9".into(),
        key=>format!("{key:?}"),
    }
}

#[cfg(any(test,target_os="linux"))]
fn root_navigation_key(key: Key) -> bool {
    client::voice::ptt::root_reserved_key(&root_key_name(key))
}

/// egui 0.37 carries modifier updates as input events rather than a
/// RawInput.modifiers field. A raw hook runs before the next input state is
/// applied: retain the same ROOT context's previous held state, then fence the
/// entire new batch on any modifier snapshot. A press-and-release within one
/// batch must not turn a chord into a PTT grant.
#[cfg(any(test, target_os = "linux"))]
fn voice_modifiers_in_batch(held: Modifiers, events: &[egui::Event]) -> bool {
    held != Modifiers::NONE || events.iter().any(|event| match event {
        egui::Event::ModifiersChanged(modifiers)
        | egui::Event::Key { modifiers, .. }
        | egui::Event::PointerButton { modifiers, .. }
        | egui::Event::MouseWheel { modifiers, .. } => *modifiers != Modifiers::NONE,
        _ => false,
    })
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn root_voice_held_modifiers(
    ctx: &egui::Context,
    raw: &egui::RawInput,
) -> Option<Modifiers> {
    // The native hook runs before egui applies this batch; do not borrow
    // previous held input from another viewport.
    (ctx.viewport_id() == raw.viewport_id).then(|| ctx.input(|input| input.modifiers))
}

impl super::BigPicture {
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn root_voice_batch_blocked(
        raw: &egui::RawInput,
        held_modifiers: Option<Modifiers>,
    ) -> bool {
        // Fail closed if the matching viewport's prior modifiers are unknown.
        // A modifier edge anywhere in the native batch also fences the batch.
        held_modifiers.is_none_or(|held| voice_modifiers_in_batch(held, &raw.events))
            || raw.events.iter().any(|event| matches!(
                event,
                egui::Event::Key { key, physical_key, pressed: true, .. }
                    if root_navigation_key(*key)
                        || physical_key.is_some_and(root_navigation_key)
            ))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn voice_context_open(&self, ctx: &egui::Context, visible: bool) -> bool {
        visible && self.active && !self.in_game() && !self.osk_open()
            && self.menu.is_none() && self.quick_access.is_none() && !self.pin_modal_open()
            && !self.cloud_conflict.is_open() && !self.launch_dialog && !self.activate_product.is_open()
            && self.shortcut_picker.is_none() && self.game_gear_menu.is_none()
            && self.library_filter_drawer.is_none() && !self.guide_chord_sheet
            && !super::screens::voice_review_blocks_ptt(ctx, self.page(), self.page_focus_epoch)
            && ctx.viewport_id() == egui::ViewportId::ROOT && !ctx.egui_wants_keyboard_input()
            && !ctx.input(|i| i.modifiers != Modifiers::NONE)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use crate::odin_resume::{Input, InputStamp};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type SampleFrame = (InputStamp, LauncherPadFrame);
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
type SampleFrame = LauncherPadFrame;

// Either the first fresh press or the UI may observe wake first. Give each
// generation its own queue so a late UI reset never drains that fresh press.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type SharedRoute = std::sync::Arc<std::sync::Mutex<PadRoute>>;

// One writer (launcher poll), one reader. A blur and refocus can both
// occur between physical samples. A plain focused flag would miss them.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Default)]
struct PadFocus(std::sync::Arc<PadFlags>);

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Default)]
struct PadFlags {
    stamp: std::sync::atomic::AtomicU64,
    inventory_changed: AtomicBool,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl PadFocus {
    fn stamp(&self) -> u64 {
        self.0.stamp.load(Ordering::Acquire)
    }

    fn take_inventory_change(&self) -> bool {
        self.0.inventory_changed.swap(false, Ordering::AcqRel)
    }

    fn set(&self, focused: bool) -> bool {
        let previous = self.stamp();
        if (previous & 1 == 0) == focused {
            return false;
        }
        if !focused { pad_voice::arm(None); }
        self.0.stamp.store(previous.wrapping_add(1), Ordering::Release);
        true
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn pad_focus_changed(ctx: &egui::Context, focused: bool) -> bool {
    ctx.data(|d| d.get_temp::<PadFocus>(egui::Id::NULL)).is_some_and(|focus| focus.set(focused))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct PadRoute {
    input: Input,
    stamp: InputStamp,
    tx: mpsc::Sender<PadEvent>,
    pending: Option<mpsc::Receiver<PadEvent>>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl PadRoute {
    fn rotate(&mut self, stamp: InputStamp) {
        if stamp != self.stamp {
            let (tx, rx) = mpsc::channel();
            self.stamp = stamp;
            self.tx = tx;
            self.pending = Some(rx);
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl super::BigPicture {
    pub(crate) fn invalidate_input(&mut self, ctx: &egui::Context, preparing: bool) {
        pad_voice::arm(None);
        if let Some(route) = ctx.data(|d| d.get_temp::<SharedRoute>(egui::Id::NULL)) {
            let mut route = route.lock().unwrap_or_else(|e| e.into_inner());
            let stamp = route.input.stamp();
            route.rotate(stamp);
            if let Some(rx) = route.pending.take() {
                self.pad = Some(rx);
            }
        } else if let Some(rx) = &self.pad {
            rx.try_iter().for_each(drop);
        }
        menu_chords::set_guide_sheet(ctx, &mut self.guide_chord_sheet, &mut self.guide_chord_visit,
            self.page_focus_epoch, Some(false));
        self.discard_root_input(Some(ctx));
        self.invalidate_pad_test();
        self.odin.invalidate_input(preparing);
    }

    // A tray hide must revoke the launcher panel even if it never draws
    // another frame. The independent in-game layer keeps its own focus.
    pub(crate) fn discard_hidden_input(&mut self) {
        pad_voice::arm(None);
        self.discard_root_input(None);
        if let Some(rx) = &self.pad {
            for event in rx.try_iter() {
                if let PadEvent::Connected(n) = event {
                    self.pads = n;
                }
            }
        }
    }

    // The launcher and the in-game layer have independent focus owners.
    // Never drain the SDL queue here: Guide must still wake a hidden launcher.
    pub(super) fn guard_launcher(&mut self, ctx: &egui::Context, visible: bool, state: &client::State) {
        let voice_open = self.voice_context_open(ctx,visible) && ctx.input(|i|i.raw.focused
            && i.viewport().focused!=Some(false) && i.viewport().minimized!=Some(true)
            && !i.events.iter().any(|e|matches!(e,egui::Event::WindowFocused(false))
                || matches!(e,egui::Event::Key{key,pressed:true,..} if root_navigation_key(*key))));
        pad_voice::arm(voice_open.then(||pad_voice::scope(state)).flatten());
        if visible && self.active && self.page() == super::Page::Settings
            && ctx.data(|d| d.get_temp::<PadFocus>(egui::Id::NULL)).is_some_and(|focus| focus.take_inventory_change())
        {
            self.settings.invalidate_pad_inventory();
        }
        if self.quick_access.as_ref().is_some_and(|qa| qa.section == super::quick_access::Section::Decky) {
            let focused = visible && ctx.input(|i| {
                i.raw.focused
                    && i.viewport().focused != Some(false)
                    && i.viewport().minimized != Some(true)
                    && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
            });
            self.guard_decky(focused, state);
        }
    }

    pub(super) fn guard_decky(&mut self, focused: bool, state: &client::State) -> bool {
        let Some(qa) = self.quick_access.as_mut().filter(|qa| qa.section == super::quick_access::Section::Decky) else {
            return false;
        };
        let detail = match self.stack.last() {
            Some(super::Page::Game(id) | super::Page::GameManage(id)) => Some(*id),
            _ => None,
        };
        let detached = qa.guard_decky(focused, self.playback, detail, state);
        if detached {
            self.queued.clear();
            self.pointer_hint = None;
        }
        detached
    }

    fn discard_root_input(&mut self, ctx: Option<&egui::Context>) {
        reset_voice_ptt();
        drop(self.quick_access.take());
        self.menu = None;
        self.guide_zoom = Default::default();
        menu_chords::clear_guide_visit(&mut self.guide_chord_sheet, &mut self.guide_chord_visit);
        self.cloud_conflict.close();
        self.queued.clear();
        self.drafts.cancel_confirmation();
        self.chat_nudge = 0.0;
        self.modal_keys.clear();
        self.handoff_tap = None;
        self.pointer_hint = None;
        self.wheel = 0.0;
        self.shot_wheel = 0.0;
        self.key_pop = None;
        self.focus.pause_frame();
        self.osk.discard_presses();
        self.osk.ctrl = false;
        self.osk.alt = false;
        self.osk.shift = false;
        self.osk.focus.pause_frame();
        self.osk.cancel_confirm();
        self.osk.update_touchpads(Default::default(), false);
        if let Some(ctx) = ctx {
            super::observe_quick_chat_confirm_down(ctx, false);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Press {
    Move(Dir),
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Lt,
    Rt,
    L3,
    R3,
    /// Right-stick vertical scroll tick: positive scrolls down, negative scrolls up.
    Scroll(i8),
    Start,
    Select,
    Guide,
    QuickAccess,
    /// Guide + X (or hardware keyboard toggle): show/hide the overlay OSK.
    ToggleOsk,
    /// Guide + RB: capture a local screenshot of the active game.
    Screenshot,
    /// Guide + Select (Back): save the most recent rolling clip asynchronously.
    SaveClip,
    /// Guide + LS vertical: step display brightness (+1 up, -1 down).
    BrightnessStep(i8),
    VolumeStep(i8),
    VolumeMute,
    /// Guide + LB: toggle screen magnifier.
    ToggleMagnifier,
    /// Guide + B sustained hold: prompt to force-quit active game.
    ForceQuitPrompt,
}

/// Actual projected primary contact batch, shared by ordinary focus and
/// drawer scrolling. An event is not permission to retarget a retired touch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PrimaryProjection {
    pub(super) last: Option<bool>,
    pub(super) down_edge: bool,
    pub(super) up_edge: bool,
    pub(super) held_after: bool,
    // Some(awaiting_up): retire the whole batch, not just later events.
    pub(super) retired: Option<bool>,
}

pub(super) fn primary_projection(events: &[egui::Event], held_before: bool) -> PrimaryProjection {
    use egui::{Event, PointerButton, TouchPhase, MouseWheelSource};
    let mut out = PrimaryProjection { held_after: held_before, ..Default::default() };
    let mut bad = false;
    let mut lost = false;
    let mut native_end = false;
    let mut gone_awaiting_up = false;
    let mut native_contact = None;
    let mut native_start = false;
    let mut cancelled_touch = false;
    for event in events {
        match *event {
            Event::PointerButton { button: PointerButton::Primary, pressed, .. } => {
                // A single down/up is one tap; a second down, another up,
                // or old up followed by new down is ambiguous within one
                // owner/frame. Never let the last edge retarget that batch.
                bad |= if pressed { out.down_edge || out.up_edge || gone_awaiting_up }
                    else { out.up_edge };
                out.last = Some(pressed);
                out.down_edge |= pressed;
                out.up_edge |= !pressed;
                out.held_after = pressed;
                if pressed { native_end = false; }
                else { gone_awaiting_up = false; }
            }
            Event::Touch { device_id, id, phase, .. } => {
                let contact = (device_id, id);
                // Native multi-touch has no unambiguous one-pointer owner.
                bad |= native_contact.is_some_and(|old| old != contact);
                native_contact = Some(contact);
                match phase {
                    TouchPhase::Cancel => { cancelled_touch = true; bad = true; }
                    TouchPhase::Start => { native_start = true; native_end = false; }
                    TouchPhase::End => native_end = true,
                    TouchPhase::Move => {}
                }
            }
            // A known native End can precede Gone and its projected up, but
            // only that terminal up in the same batch proves a normal drain.
            Event::PointerGone if out.held_after => {
                if native_end { gone_awaiting_up = true; }
                else { bad = true; }
            }
            Event::WindowFocused(false) => lost = true,
            // Old compositor momentum before a new down is not that tap.
            // Momentum during an already held projection retires the contact.
            Event::MouseWheel { source: MouseWheelSource::Momentum, delta, .. }
                if out.held_after && delta.x.is_finite() && delta.y.is_finite()
                    && (delta.x != 0.0 || delta.y != 0.0) => bad = true,
            _ => {}
        }
    }
    // A new native finger while the old projection is held, without a
    // corresponding fresh primary down, is not the old contact's start.
    bad |= gone_awaiting_up || (native_start && held_before && !out.down_edge);
    if bad || (lost && (held_before || out.down_edge || out.up_edge)) {
        out.retired = Some(out.last.unwrap_or(held_before || cancelled_touch));
    }
    out
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(super) struct NativeDeckyInputDrain {
    until: Option<Instant>,
    queued_guide_until: Option<Instant>,
    keys: Vec<Key>,
    buttons: Vec<egui::PointerButton>,
    touches: Vec<(egui::TouchDeviceId, egui::TouchId)>,
    raw_activity: bool,
}

// The native bridge first repeats at 380 ms; SDL's slow setting is 480 ms.
// Neither gives this drawer a release in a flattened Press. Drain a full
// first-repeat interval and extend on every repeat/scroll tick. Physical
// keyboard and touch remain blocked until the actual raw release as well.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const NATIVE_DECKY_QUIET: Duration = Duration::from_millis(500);

// The bridge Gate emits Guide on release, with a 3 s held-button escape.
// A press-only Guide during that bound is ambiguous, unlike a fresh raw
// keyboard edge. Keep QAM freely available, with no capture reset/device IO.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const NATIVE_DECKY_GUIDE_TAIL: Duration = Duration::from_millis(3100);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NativeDeckyInputDrain {
    pub(super) fn arm(&mut self, now: Instant) {
        self.until = Some(now + NATIVE_DECKY_QUIET);
        self.queued_guide_until = Some(now + NATIVE_DECKY_GUIDE_TAIL);
    }

    pub(super) fn blocked(&self) -> bool {
        self.until.is_some()
    }

    /// Track actual seat levels before egui translates or consumes anything.
    /// During retirement egui needs releases to clear old state, but not a
    /// pointer-up at the location of an unrelated widget on the returned page.
    pub(super) fn prepare_raw(&mut self, events: &mut Vec<egui::Event>, now: Instant) {
        use egui::{Event, TouchPhase};
        let blocked = self.blocked();
        let mut wheel = false;
        self.raw_activity = false;
        events.retain_mut(|event| {
            match event {
                Event::Key { key, physical_key, pressed, repeat, .. } => {
                    let seat_key = physical_key.unwrap_or(*key);
                    let was_down = self.keys.contains(&seat_key);
                    if *pressed && !was_down {
                        self.keys.push(seat_key);
                    } else if !*pressed {
                        self.keys.retain(|held| *held != seat_key);
                    }
                    self.raw_activity = true;
                    !blocked || !*pressed || (*key == Key::F2 && !was_down && !*repeat)
                }
                Event::PointerButton { pos, button, pressed, .. } => {
                    if *pressed && !self.buttons.contains(button) {
                        self.buttons.push(*button);
                    } else if !*pressed {
                        self.buttons.retain(|held| *held != *button);
                    }
                    self.raw_activity = true;
                    if blocked && !*pressed {
                        *pos = egui::pos2(-100.0, -100.0);
                    }
                    !blocked || !*pressed
                }
                Event::Touch { device_id, id, phase, pos, .. } => {
                    let touch = (*device_id, *id);
                    let released = matches!(*phase, TouchPhase::End | TouchPhase::Cancel);
                    if released {
                        self.touches.retain(|held| *held != touch);
                    } else if !self.touches.contains(&touch) {
                        self.touches.push(touch);
                    }
                    self.raw_activity = true;
                    if blocked && released {
                        *phase = TouchPhase::Cancel;
                        *pos = egui::pos2(-100.0, -100.0);
                    }
                    !blocked || released
                }
                Event::MouseWheel { .. } => {
                    wheel = true;
                    self.raw_activity = true;
                    !blocked
                }
                Event::PointerGone => true,
                Event::PointerMoved(_) => !blocked,
                Event::Text(_) | Event::Ime(_) | Event::Paste(_) | Event::Copy | Event::Cut => {
                    self.raw_activity = true;
                    !blocked
                }
                _ => !blocked,
            }
        });
        if blocked && wheel {
            self.until = Some(now + NATIVE_DECKY_QUIET);
        }
    }

    pub(super) fn observe_presses(&mut self, presses: &[Press], now: Instant) {
        if self.blocked() && presses.iter().any(|p| matches!(p, Press::Move(_) | Press::Scroll(_))) {
            self.until = Some(now + NATIVE_DECKY_QUIET);
        }
    }

    pub(super) fn permits(&self, press: Press, raw_keyboard: bool, now: Instant) -> bool {
        press == Press::QuickAccess || (!self.blocked()
            && (press != Press::Guide || raw_keyboard
                || self.queued_guide_until.is_none_or(|until| now >= until)))
    }

    /// This paint was already inert. Do not deliver its input as part of the
    /// following active paint, including a release arriving at the deadline.
    pub(super) fn finish_paint(&mut self, now: Instant, queued: bool) -> Option<Duration> {
        let until = self.until?;
        if let Some(wait) = until.checked_duration_since(now).filter(|wait| !wait.is_zero()) {
            return Some(wait);
        }
        if !queued && !self.raw_activity && self.keys.is_empty()
            && self.buttons.is_empty() && self.touches.is_empty()
        {
            self.until = None;
            return None;
        }
        if self.keys.is_empty() && self.buttons.is_empty() && self.touches.is_empty() {
            return Some(Duration::ZERO);
        }
        None
    }
}

/// Only system hotkeys cross the background boundary. A/B and navigation
/// stay with the fullscreen game, including the partner of a Guide chord.
fn is_background_hotkey(p: Press) -> bool {
    matches!(p, Press::Guide | Press::QuickAccess | Press::ToggleOsk | Press::Screenshot | Press::SaveClip)
}

/// What the last input came from: hints show buttons or keys to match.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Device {
    #[default]
    Keyboard,
    Pad,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum ButtonHintMode {
    #[default]
    Auto,
    Controller,
    Keyboard,
}

impl ButtonHintMode {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Controller, Self::Keyboard];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => i18n::t!("Auto"),
            Self::Controller => i18n::t!("Controller"),
            Self::Keyboard => i18n::t!("Keyboard"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForceQuitTicket {
    source: u32,
    generation: u64,
}

#[cfg(test)]
impl ForceQuitTicket {
    pub(super) fn fixture(source: u32, generation: u64) -> Self { Self { source, generation } }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForceQuitEvent {
    Prompt(ForceQuitTicket),
    Neutral(ForceQuitTicket),
    Revoked(ForceQuitTicket),
}

/// One continuous physical direction on one reader source. Only an X
/// actually accepted by the owning Library filter visit can retire it.
#[derive(Clone, Default)]
pub struct LibraryDirectionHold(std::sync::Arc<AtomicBool>);

impl LibraryDirectionHold {
    pub(super) fn retired(&self) -> bool { self.0.load(Ordering::Acquire) }
}

/// Keep at most one observed hold per source/direction for this drawer visit.
#[derive(Default)]
pub(super) struct LibraryFilterRepeatHolds(HashMap<(u32, usize), LibraryDirectionHold>);

impl LibraryFilterRepeatHolds {
    pub(super) fn observe(&mut self, source: u32, dir: Dir, hold: LibraryDirectionHold) {
        self.0.retain(|_, hold| std::sync::Arc::strong_count(&hold.0) > 1);
        let direction = match dir { Dir::Up => 0, Dir::Down => 1, Dir::Left => 2, Dir::Right => 3 };
        self.0.insert((source, direction), hold);
    }

    pub(super) fn clear(&mut self) { self.0.clear(); }

    pub(super) fn retire(&mut self) {
        for (_, hold) in self.0.drain() {
            hold.0.store(true, Ordering::Release);
        }
    }
}

/// Weak identity of one pad's uninterrupted, genuinely long Guide hold. Only
/// its HeldDirections owns the strong reference: unplug, rebaseline or the
/// next Guide press invalidates even a chord already in the ROOT mailbox.
#[derive(Clone, Debug)]
pub struct GuideSheetHold(std::sync::Weak<()>);
impl PartialEq for GuideSheetHold {
    fn eq(&self, other: &Self) -> bool { self.0.ptr_eq(&other.0) }
}
impl Eq for GuideSheetHold {}
impl GuideSheetHold {
    pub(super) fn live(&self) -> bool { self.0.strong_count() != 0 }
}

#[derive(Default)]
struct SheetZoomEdges {
    count: usize,
    witness: Option<GuideSheetHold>,
}
impl SheetZoomEdges {
    fn observe(&mut self, owner: Option<GuideSheetHold>, new_presses: &[Press]) {
        let n = new_presses.iter().filter(|p| **p == Press::ToggleMagnifier).count();
        if n != 0 { self.count += n; self.witness = owner; }
    }
    fn event(&mut self, published: Option<&GuideSheetHold>) -> Option<PadEvent> {
        let key = self.witness.take()?;
        (self.count == 1 && Some(&key) == published && key.live()).then_some(PadEvent::GuideSheetZoom(key))
    }
}

pub enum PadEvent {
    // Actual producer batch generation, not a new action. A tester exit
    // retires events already in transit even if the old sender races ROOT.
    QuickTestStamped(u64, Box<PadEvent>),
    /// Modal-only pad receipt tied to the exact capture visit and raw inventory epoch.
    CaptureStamped(menu_chords::EditScope, u64, u64, Box<PadEvent>),
    Press(Press),
    /// Independent physical Guide+View on the previously presented public ROOT Accessibility page.
    ReaderViewChord(ReaderViewTicket),
    /// The ordinary Move plus this producer's fresh/repeat evidence. ROOT crop
    /// uses it only for a focused edit; horizontal FPS proof keeps its scope.
    NavigationMove {
        dir: Dir, source: u32, repeated: bool, fps: Option<QamFpsMoveReceipt>,
        hold: Option<LibraryDirectionHold>,
    },
    /// Native replay chord stamped at the actual physical reader's enqueue.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Replay(super::ReplayQueueStamp),
    /// Exact native screenshot chord stamp at the existing reader's enqueue.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Screenshot(Option<crate::overlay::shot_route::PadStamp>),
    /// On the same existing physical reader, not a synthetic UI release.
    ForceQuitWitness(ForceQuitEvent),
    /// Live touchpad contacts (`[left, right]` on dual-pad devices such as Steam Deck).
    Touchpads([client::TouchpadFinger; 2]),
    /// Source vanished or two controllers competed for the same contacts.
    CancelTouchpads,
    /// Whether the confirm button (A, or B when swapped) is currently held down.
    /// A genuine release carries its physical press time, never a Guide chord or unplug.
    ConfirmDown(bool, Option<Instant>, Instant),
    /// The existing standalone Press::X with its unambiguous physical hold.
    /// Receivers outside the launcher OSK still see the original short action.
    OskHeldXPress,
    /// Drop only the OSK hold. No new action is associated with this edge.
    CancelOskXHold,
    /// How many controllers are connected now.
    Connected(usize),
    /// Whether a controller is holding Guide long enough to display the shortcut chord sheet.
    GuideChordSheet(bool, Option<GuideSheetHold>),
    /// Fresh LB from the exact long hold, never a close/release edge.
    GuideSheetZoom(GuideSheetHold),
}

// XInput / client::pads button bits.
const BTN_DPAD_UP: u16 = 0x0001;
const BTN_DPAD_DOWN: u16 = 0x0002;
const BTN_DPAD_LEFT: u16 = 0x0004;
const BTN_DPAD_RIGHT: u16 = 0x0008;
const BTN_START: u16 = 0x0010;
const BTN_BACK: u16 = 0x0020;
const BTN_LSTICK: u16 = 0x0040;
const BTN_RSTICK: u16 = 0x0080;
const BTN_LB: u16 = 0x0100;
const BTN_RB: u16 = 0x0200;
const BTN_GUIDE: u16 = 0x0400;
const BTN_A: u16 = 0x1000;
const BTN_B: u16 = 0x2000;
const BTN_X: u16 = 0x4000;
const BTN_Y: u16 = 0x8000;


// Only ROOT publishes a genuinely presented public Accessibility visit.
// No fallback derives this capability from playback or a replay queue stamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ReaderViewScope {
    pub(super) owner: u64,
    pub(super) login: u64,
    pub(super) login_generation: u64,
    pub(super) visit: u64,
    pub(super) wake: u64,
    pub(super) focus: egui::Id,
    pub(super) before: super::system::accessibility::ReaderSettings,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReaderViewTicket {
    scope: ReaderViewScope,
    serial: u64,
}
#[derive(Clone, Copy, Default)]
struct ReaderViewGate {
    serial: u64,
    offered: Option<ReaderViewTicket>,
    painted: Option<(u64,u64)>,
    pending: Option<(ReaderViewTicket,u64)>,
}
impl ReaderViewGate {
    fn publish(&mut self, scope: Option<ReaderViewScope>, pass: (u64,u64)) {
        if self.offered.map(|v|v.scope)!=scope {
            self.pending=None;
            self.serial=self.serial.saturating_add(1);
            self.offered=scope.filter(|_|self.serial!=u64::MAX).map(|scope|ReaderViewTicket{scope,serial:self.serial});
        }
        self.painted=self.offered.map(|_|pass);
    }
    fn retain(&mut self, scope: Option<ReaderViewScope>) {
        if self.offered.map(|v|v.scope)!=scope || scope.is_none() {
            self.publish(None,(0,0));
        }
    }
    fn admit(&mut self, ticket:ReaderViewTicket, frame:u64)->bool{
        if self.offered!=Some(ticket)||self.pending.is_some(){return false;}
        self.pending=Some((ticket,frame));
        true
    }
    fn take(&mut self,scope:Option<ReaderViewScope>,frame:u64)->Option<ReaderViewScope>{
        let (ticket,received)=self.pending.take()?;
        let permitted=self.offered==Some(ticket)&&Some(ticket.scope)==scope
            &&frame.checked_sub(received).is_some_and(|age|age<=1);
        // The packet's offer is single-use even when final confirmation fails.
        self.publish(None,(frame,0));
        permitted.then_some(ticket.scope)
    }
}
fn reader_view_key()->egui::Id{egui::Id::new("w52-reader-view-root-gate")}
fn reader_view_gate(ctx:&egui::Context, update:impl FnOnce(&mut ReaderViewGate)){
    let id=reader_view_key();
    ctx.data_mut(|d|{
        let mut gate=d.get_temp::<ReaderViewGate>(id).unwrap_or_default();
        update(&mut gate);
        d.insert_temp(id,gate);
    });
}
fn reader_view_offer(ctx:&egui::Context)->Option<ReaderViewTicket>{
    ctx.data(|d|d.get_temp::<ReaderViewGate>(reader_view_key())).and_then(|g|g.offered)
}
pub(super) fn publish_reader_view(ctx:&egui::Context,scope:Option<ReaderViewScope>){
    if ctx.viewport_id()!=egui::ViewportId::ROOT{return;}
    let pass=(ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr());
    reader_view_gate(ctx,|g|g.publish(scope,pass));
}
pub(super) fn retain_reader_view(ctx:&egui::Context,scope:Option<ReaderViewScope>){
    if ctx.viewport_id()==egui::ViewportId::ROOT{reader_view_gate(ctx,|g|g.retain(scope));}
}
pub(super) fn retire_unpainted_reader_view(ctx:&egui::Context){
    if ctx.viewport_id()!=egui::ViewportId::ROOT{return;}
    let pass=(ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr());
    reader_view_gate(ctx,|g|{
        if g.painted!=Some(pass){g.publish(None,pass);}
    });
}
pub(super) fn admit_reader_view(ctx:&egui::Context,ticket:ReaderViewTicket)->bool{
    let frame=ctx.cumulative_frame_nr();let mut ok=false;
    reader_view_gate(ctx,|g|ok=g.admit(ticket,frame));ok
}
pub(super) fn cancel_reader_view_pending(ctx:&egui::Context){
    let pass=(ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr());
    reader_view_gate(ctx,|g|{if g.pending.is_some(){g.publish(None,pass);}});
}
pub(super) fn take_reader_view(ctx:&egui::Context,scope:Option<ReaderViewScope>)->Option<ReaderViewScope>{
    let frame=ctx.cumulative_frame_nr();let mut result=None;
    reader_view_gate(ctx,|g|result=g.take(scope,frame));result
}

#[derive(Clone,Copy)]
struct ReaderPadSource { id:u32, fallback:Option<client::pads::FallbackQuickTestStamp> }
impl ReaderPadSource {
    fn of(sample:&client::LauncherPadSample)->Self{Self{id:sample.id,fallback:sample.fallback_quicktest}}
    fn matches(self,sample:&client::LauncherPadSample)->bool{
        self.id==sample.id&&match(self.fallback,sample.fallback_quicktest){
            (Some(old),Some(new))=>new.at_or_after(old),
            (None,None)=>true,
            _=>false,
        }
    }
}
fn reader_pad_analog_neutral(p:&client::LauncherPadSample)->bool{
    !p.misc&&[p.lx,p.ly,p.rx,p.ry].into_iter().all(|v|v.is_finite()&&v.abs()<=0.20)
        &&[p.lt,p.rt].into_iter().all(|v|v.is_finite()&&(0.0..=TRIGGER_RELEASE_THRESHOLD).contains(&v))
        &&p.touchpads.iter().all(|t|!t.down&&!t.click)
}
fn reader_pad_neutral(p:&client::LauncherPadSample)->bool{p.buttons==0&&reader_pad_analog_neutral(p)}

// Monotonic inventory generation; low bit means the new raw inventory has
// actually been observed neutral. It is independent of Settings' take flag.
type CapturePadMark = std::sync::Arc<std::sync::atomic::AtomicU64>;
fn capture_pad_key() -> egui::Id { egui::Id::new("w53-capture-pad-inventory") }
pub(crate) fn capture_pad_mark(ctx: &egui::Context) -> Option<u64> {
    ctx.data(|d| d.get_temp::<CapturePadMark>(capture_pad_key()))
        .map(|mark| mark.load(Ordering::Acquire))
}
#[derive(Default)]
struct CaptureInventory {
    sources: Option<(usize, Vec<ReaderPadSource>)>,
}
impl CaptureInventory {
    fn observe(&mut self, frame: &LauncherPadFrame, mark: &std::sync::atomic::AtomicU64) {
        let unchanged = self.sources.as_ref().is_some_and(|(count, sources)|
            *count == frame.connected && sources.len() == frame.pads.len()
                && frame.pads.iter().all(|pad| sources.iter().any(|old| old.matches(pad))));
        let old = mark.load(Ordering::Relaxed);
        let mut next = if unchanged { old } else { (old & !1).wrapping_add(2) };
        if frame.connected == frame.pads.len() && frame.pads.iter().all(reader_pad_neutral) {
            next |= 1;
        }
        self.sources = Some((frame.connected, frame.pads.iter().map(ReaderPadSource::of).collect()));
        mark.store(next, Ordering::Release);
    }
}
#[cfg(test)]
#[test]
fn w53_capture_modal_same_count_swap_retires_held_pad() {
    use menu_chords::{Draft, DraftEdge, EditScope, MenuChords, Which};
    use egui::{Context, RawInput, ViewportId};
    let pad = |id, buttons| client::LauncherPadSample { id, buttons, ..Default::default() };
    let raw = |sample| LauncherPadFrame { connected: 1, pads: vec![sample] };
    for (press, edge, buttons) in [
        (Press::Y, DraftEdge::Reset, BTN_Y),
        (Press::Move(Dir::Left), DraftEdge::Previous, BTN_DPAD_LEFT),
        (Press::Move(Dir::Right), DraftEdge::Next, BTN_DPAD_RIGHT),
        (Press::B, DraftEdge::Cancel, BTN_B),
        (Press::A, DraftEdge::Confirm, BTN_A),
    ] {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mark = CapturePadMark::default();
        ctx.data_mut(|d| d.insert_temp(capture_pad_key(), mark.clone()));
        let mut inventory = CaptureInventory::default();
        inventory.observe(&raw(pad(10, 0)), &mark);
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            let mut draft = Draft::new(EditScope {
                owner: crate::app::ScreenshotUiScope::synthetic(11, 12, Some(13)),
                visit: 14, opened: 15, viewport: ViewportId::ROOT,
            }, Which::Manual, MenuChords::default(), ui.ctx().cumulative_frame_nr());
            draft.update(Some(serde_json::from_value(serde_json::json!({
                "key":"R","shift":true,"ctrl":true,"alt":false
            })).unwrap()));
            menu_chords::store_draft(ui.ctx(), Some(draft));
        });
        textures.finish(&mut output);
        let before = menu_chords::draft(&ctx).unwrap();
        let old = stamp_capture_pad(&ctx, PadEvent::Press(press));
        inventory.observe(&raw(pad(11, buttons)), &mark);
        let held = stamp_capture_pad(&ctx, PadEvent::Press(press));
        // 1->1 raw source replacement (including Back/confirm) retires the
        // actual queued envelope before a new modal root frame can consume it.
        assert!(capture_current_event(&ctx, old).is_none());
        assert!(capture_current_event(&ctx, held).is_none());
        let old_confirm = stamp_capture_pad(&ctx, PadEvent::ConfirmDown(false, Some(Instant::now()), Instant::now()));
        inventory.observe(&raw(pad(11, 0)), &mark);
        assert!(capture_current_event(&ctx, old_confirm).is_none());
        assert_eq!(menu_chords::draft(&ctx).unwrap().value, before.value);
        // Same source now physically neutral then fresh. Only its fresh
        // receipt can enter the production DraftEdge reducer.
        inventory.observe(&raw(pad(11, buttons)), &mark);
        let fresh = stamp_capture_pad(&ctx, PadEvent::Press(press));
        assert!(matches!(capture_current_event(&ctx, fresh), Some(PadEvent::Press(p)) if p == press));
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            begin_capture_pad_drain(ctx);
            menu_chords::queue_draft_pad(ctx, edge);
            let mut draft = menu_chords::draft(ctx).unwrap();
            let taken = menu_chords::take_draft_edge(ctx, &mut draft);
            match edge {
                DraftEdge::Cancel | DraftEdge::Confirm => {
                    assert_eq!(taken, edge);
                    assert_eq!(draft.value, before.value);
                }
                DraftEdge::Reset => assert_eq!(draft.value, draft.initial.get(draft.which).cloned()),
                _ => assert_ne!(draft.value, before.value),
            }
            let once = draft.value.clone();
            assert_eq!(menu_chords::take_draft_edge(ctx, &mut draft), DraftEdge::None);
            assert_eq!(draft.value, once);
            menu_chords::store_draft(ctx, Some(draft));
        });
        textures.finish(&mut output);
        let retired = stamp_capture_pad(&ctx, PadEvent::Press(press));
        inventory.observe(&LauncherPadFrame::default(), &mark);
        assert!(capture_current_event(&ctx, retired).is_none());
    }
}

fn capture_pad_event(event: &PadEvent) -> bool {
    matches!(event, PadEvent::Press(Press::A | Press::B | Press::Y | Press::Move(Dir::Left | Dir::Right))
        | PadEvent::NavigationMove { dir: Dir::Left | Dir::Right, .. }
        | PadEvent::ConfirmDown(..))
}
fn stamp_capture_pad(ctx: &egui::Context, event: PadEvent) -> PadEvent {
    if capture_pad_event(&event)
        && let Some(draft) = menu_chords::draft(ctx)
        && let Some(mark) = capture_pad_mark(ctx)
    {
        PadEvent::CaptureStamped(draft.scope, draft.frame, mark, Box::new(event))
    } else { event }
}
// The queue can outlive multiple poll calls before one ROOT draw. A new
// raw generation retires the old queued pad actions before new admission.
fn capture_drain_key() -> egui::Id { egui::Id::new("w53-capture-pad-drain") }
pub(super) fn begin_capture_pad_drain(ctx: &egui::Context) -> bool {
    let next = menu_chords::draft(ctx).zip(capture_pad_mark(ctx))
        .map(|(draft, mark)| (draft.scope, draft.frame, mark));
    ctx.data_mut(|d| {
        let key = capture_drain_key();
        let old = d.get_temp::<(menu_chords::EditScope, u64, u64)>(key);
        if let Some(next) = next { d.insert_temp(key, next); }
        else { d.remove::<(menu_chords::EditScope, u64, u64)>(key); }
        old != next && next.is_some()
    })
}
pub(super) fn captured_drain_mark(ctx: &egui::Context, draft: &menu_chords::Draft) -> Option<u64> {
    let current = capture_pad_mark(ctx)?;
    let proof = ctx.data(|d| d.get_temp::<(menu_chords::EditScope, u64, u64)>(capture_drain_key()));
    (proof == Some((draft.scope, draft.frame, current)) && current & 1 != 0).then_some(current)
}
pub(super) fn capture_current_event(ctx: &egui::Context, event: PadEvent) -> Option<PadEvent> {
    match event {
        PadEvent::CaptureStamped(scope, opened, mark, inner) =>
            (capture_pad_event(&inner) && mark & 1 != 0 && capture_pad_mark(ctx) == Some(mark)
                && menu_chords::draft(ctx).is_some_and(|d| d.scope == scope && d.frame == opened))
                .then_some(*inner),
        // A press already queued before an editor opened has no visit receipt.
        other if capture_pad_event(&other) && menu_chords::draft(ctx).is_some()
            && capture_pad_mark(ctx).is_some() => None,
        other => Some(other),
    }
}
#[derive(Clone,Copy)]
struct ReaderReserved {source:ReaderPadSource, ticket:Option<ReaderViewTicket>, spent:bool}
#[derive(Clone,Copy)]
struct ReaderViewClaim {source:u32,ticket:Option<ReaderViewTicket>}
impl ReaderViewClaim{
    fn for_sample(claim:Option<Self>,sample:&client::LauncherPadSample,eligible_root:bool)->Option<Self>{
        claim.filter(|claim|claim.source==sample.id).or_else(||{
            // Ambiguous/view-first/uncorroborated pairs on a genuinely
            // eligible ROOT page are inert, not a fallback clip. Outside
            // that page only a previously reserved exact source can retire.
            (eligible_root&&sample.buttons&(BTN_GUIDE|BTN_BACK)==(BTN_GUIDE|BTN_BACK))
                .then_some(Self{source:sample.id,ticket:None})
        })
    }
    fn take_save_clip(self,source:u32,before:usize,presses:&mut Vec<Press>)->Option<ReaderViewTicket>{
        if self.source!=source{return None;}
        let index=presses[before..].iter().position(|p|*p==Press::SaveClip)?;
        presses.remove(before+index);
        self.ticket
    }
}
#[cfg(test)]
impl ReaderViewTicket{
    pub(super) fn fixture()->Self{
        Self{scope:ReaderViewScope{owner:42,login:3,login_generation:4,visit:5,wake:6,
            focus:egui::Id::new("synthetic-reader-toggle"),before:Default::default()},serial:1}
    }
}
#[derive(Default)]
struct ReaderViewChord{
    previous:Option<client::LauncherPadFrame>,
    reserved:Option<ReaderReserved>,
}
impl ReaderViewChord{
    fn retire(&mut self){
        self.previous=None;
        if let Some(r)=&mut self.reserved{r.ticket=None;}
    }
    fn observe(&mut self,frame:&client::LauncherPadFrame,offer:Option<ReaderViewTicket>,active:bool)->Option<ReaderViewClaim>{
        let old=self.previous.replace(frame.clone());
        let complete=frame.connected==frame.pads.len()&&!frame.pads.is_empty()
            &&frame.pads.iter().all(|p|p.id!=0&&frame.pads.iter().filter(|q|q.id==p.id).count()==1);
        let same=complete&&old.as_ref().is_some_and(|old|old.connected==frame.connected
            &&old.pads.len()==frame.pads.len()&&old.pads.iter().all(|p|frame.pads.iter().filter(|q|ReaderPadSource::of(p).matches(q)).count()==1));
        let neutral=complete&&frame.pads.iter().all(reader_pad_neutral);
        if neutral{
            self.reserved=None;
            return None;
        }
        if self.reserved.is_none()&&same&&active&&offer.is_some()
            &&old.as_ref().is_some_and(|old|old.pads.iter().all(reader_pad_neutral)){
            let mut guides=frame.pads.iter().filter(|p|p.buttons&BTN_GUIDE!=0);
            if let Some(p)=guides.next().filter(|_|guides.next().is_none()){
                self.reserved=Some(ReaderReserved{source:ReaderPadSource::of(p),ticket:offer,spent:false});
            }
        }
        let r=self.reserved.as_mut()?;
        let p=frame.pads.iter().find(|p|r.source.matches(p));
        let valid=same&&active&&r.ticket==offer&&r.ticket.is_some()&&p.is_some_and(|p|{
            p.buttons&BTN_GUIDE!=0&&p.buttons&!(BTN_GUIDE|BTN_BACK)==0&&reader_pad_analog_neutral(p)
                &&frame.pads.iter().all(|q|q.id==p.id||reader_pad_neutral(q))
        });
        if !valid{r.ticket=None;}
        let p=p?;
        let view_edge=p.buttons&(BTN_GUIDE|BTN_BACK)==(BTN_GUIDE|BTN_BACK)
            &&old.as_ref().and_then(|old|old.pads.iter().find(|q|r.source.matches(q)))
                .is_none_or(|q|q.buttons&BTN_BACK==0);
        if view_edge{
            let ticket=if r.spent{None}else{r.ticket.take()};
            r.spent=true;
            return Some(ReaderViewClaim{source:p.id,ticket});
        }
        None
    }
}

#[cfg(test)]
mod reader_view_chord_tests{
    use super::*;
    fn frame(pads:&[(u32,u16)])->client::LauncherPadFrame{
        client::LauncherPadFrame{connected:pads.len(),pads:pads.iter().map(|&(id,buttons)|
            client::LauncherPadSample{id,buttons,..Default::default()}).collect()}
    }
    #[test]
    fn w52_reader_view_real_producer_replaces_only_scoped_save_clip(){
        let offer=ReaderViewTicket::fixture();
        for simultaneous in [false,true]{
            let mut recognizer=ReaderViewChord::default();
            let mut held=HeldDirections::default();
            let mut presses=Vec::new();
            let mut sequence=vec![0];
            if !simultaneous{sequence.push(BTN_GUIDE);}
            sequence.extend([BTN_GUIDE|BTN_BACK,BTN_GUIDE|BTN_BACK,BTN_GUIDE,0]);
            let mut tickets=0;
            for buttons in sequence{
                let raw=frame(&[(1,buttons)]);
                let claim=recognizer.observe(&raw,Some(offer),true);
                let before=presses.len();
                held.update_sample_with_swap(&raw.pads[0],&mut presses,false);
                if let Some(claim)=claim{
                    let actual=claim.take_save_clip(1,before,&mut presses);
                    if actual.is_some(){assert_eq!(actual,Some(offer));tickets+=1;}
                }
            }
            assert_eq!(tickets,1);
            assert!(!presses.contains(&Press::SaveClip));
            let raw=frame(&[(1,BTN_GUIDE|BTN_BACK)]);
            let claim=recognizer.observe(&raw,Some(offer),true).expect("joint neutral rearms");
            let before=presses.len();
            held.update_sample_with_swap(&raw.pads[0],&mut presses,false);
            assert_eq!(claim.take_save_clip(1,before,&mut presses),Some(offer));
        }
        // No public ROOT offer: the actual existing chord producer still
        // emits SaveClip irrespective of recording availability.
        let mut held=HeldDirections::default();
        let mut recognizer=ReaderViewChord::default();
        let mut presses=Vec::new();
        for buttons in [0,BTN_GUIDE,BTN_GUIDE|BTN_BACK]{
            let raw=frame(&[(1,buttons)]);
            assert!(recognizer.observe(&raw,None,false).is_none());
            held.update_sample_with_swap(&raw.pads[0],&mut presses,false);
        }
        assert_eq!(presses,[Press::SaveClip]);
    }
    #[test]
    fn w52_reader_view_rejects_view_first_unbaselined_extra_mixed_and_lost_scope(){
        let offer=ReaderViewTicket::fixture();
        let mut reversed=ReaderViewChord::default();
        for buttons in [0,BTN_BACK,BTN_GUIDE|BTN_BACK]{assert!(reversed.observe(&frame(&[(1,buttons)]),Some(offer),true).is_none());}
        let mut first=ReaderViewChord::default();
        assert!(first.observe(&frame(&[(1,BTN_GUIDE|BTN_BACK)]),Some(offer),true).is_none());
        let raw=frame(&[(1,BTN_GUIDE|BTN_BACK),(2,BTN_GUIDE|BTN_BACK)]);
        let mut ambiguous=ReaderViewChord::default();
        ambiguous.observe(&frame(&[(1,0),(2,0)]),Some(offer),true);
        assert!(ambiguous.observe(&raw,Some(offer),true).is_none());
        for pad in &raw.pads{
            let mut presses=vec![Press::SaveClip];
            assert!(ReaderViewClaim::for_sample(None,pad,true).unwrap().take_save_clip(pad.id,0,&mut presses).is_none());
            assert!(presses.is_empty());
            assert!(ReaderViewClaim::for_sample(None,pad,false).is_none());
        }
        for reason in 0..7{
            let mut c=ReaderViewChord::default();
            assert!(c.observe(&frame(&[(1,0),(2,0)]),Some(offer),true).is_none());
            assert!(c.observe(&frame(&[(1,BTN_GUIDE),(2,0)]),Some(offer),true).is_none());
            let mut changed=offer; changed.scope.visit+=1;
            match reason{
                0=>{c.observe(&frame(&[(1,BTN_GUIDE|BTN_X),(2,0)]),Some(offer),true);},
                1=>{c.observe(&frame(&[(1,BTN_GUIDE),(2,BTN_BACK)]),Some(offer),true);},
                2=>{c.observe(&frame(&[(1,BTN_GUIDE),(2,0)]),Some(changed),true);},
                3=>{c.observe(&frame(&[(1,BTN_GUIDE),(2,0)]),None,true);},
                4=>{c.observe(&frame(&[(1,BTN_GUIDE),(2,0)]),Some(offer),false);},
                5=>{c.retire();},
                _=>{c.observe(&frame(&[(1,BTN_GUIDE),(3,0)]),Some(offer),true);},
            }
            let claim=c.observe(&frame(&[(1,BTN_GUIDE|BTN_BACK),(2,0)]),Some(offer),true).expect("retire original owned chord");
            assert!(claim.ticket.is_none());
            let mut old=vec![Press::SaveClip,Press::SaveClip];
            assert!(claim.take_save_clip(1,1,&mut old).is_none());
            assert_eq!(old,[Press::SaveClip]); // never consumes another pad's earlier edge
            assert!(c.observe(&frame(&[(1,BTN_GUIDE|BTN_BACK),(2,0)]),Some(offer),true).is_none());
        }
    }
    #[test]
    fn w52_reader_view_root_offer_exact_generation_single_use_and_final_recheck(){
        let scope=ReaderViewTicket::fixture().scope;
        let mut gate=ReaderViewGate::default();
        gate.publish(Some(scope),(2,3));
        let first=gate.offered.unwrap();
        gate.publish(Some(scope),(3,4));
        assert_eq!(gate.offered,Some(first));
        assert!(gate.admit(first,3));assert!(!gate.admit(first,3));
        assert_eq!(gate.take(Some(scope),4),Some(scope));
        assert!(!gate.admit(first,4));
        gate.publish(Some(scope),(5,5));
        assert_ne!(gate.offered,Some(first));
        for mode in 0..7{
            let mut current=scope;
            match mode{0=>current.owner+=1,1=>current.login+=1,2=>current.login_generation+=1,
                3=>current.visit+=1,4=>current.wake+=1,5=>current.focus=egui::Id::new("new-focus"),
                _=>current.before.enabled=!current.before.enabled}
            gate.publish(Some(scope),(6,6));
            let old=gate.offered.unwrap();
            assert!(gate.admit(old,6));
            assert!(gate.take(Some(current),7).is_none());
            gate.publish(Some(scope),(8,8));
            assert_ne!(gate.offered,Some(old));
        }
        let old=gate.offered.unwrap();assert!(gate.admit(old,9));assert!(gate.take(Some(scope),11).is_none());
        gate.publish(Some(scope),(12,12));let old=gate.offered.unwrap();
        gate.retain(None);gate.publish(Some(scope),(13,13));assert!(!gate.admit(old,13));
    }
}

#[derive(Default)]
struct QuickTestReleaseState {
    epoch: u64,
    // Only exact native launcher generations of retired passive testers.
    // De-duplicate repeated teardown before the sole producer wakes.
    pending: std::collections::BTreeSet<u32>,
    fallback: Vec<client::pads::FallbackQuickTestStamp>,
}

impl QuickTestReleaseState {
    fn retire(&mut self, source: Option<u32>) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(source) = source.filter(|id| *id != 0) {
            self.pending.insert(source);
        }
    }

    fn begin_batch(&mut self) -> (u64, std::collections::BTreeSet<u32>) {
        (self.epoch, std::mem::take(&mut self.pending))
    }

    fn retire_with_fallback(&mut self, source: Option<u32>, fallback: Option<client::pads::FallbackQuickTestStamp>) {
        self.retire(source);
        if let Some(proof) = fallback {
            self.fallback.retain(|old| old.launcher_id() != proof.launcher_id());
            if self.fallback.len() < 64 { self.fallback.push(proof); }
        }
    }

    fn begin_batch_with_fallback(&mut self) -> (u64, std::collections::BTreeSet<u32>, Vec<client::pads::FallbackQuickTestStamp>) {
        let (epoch, pending) = self.begin_batch();
        (epoch, pending, std::mem::take(&mut self.fallback))
    }
}

#[derive(Clone, Default)]
struct QuickTestRelease(std::sync::Arc<std::sync::Mutex<QuickTestReleaseState>>);

impl QuickTestRelease {
    fn lock(&self) -> std::sync::MutexGuard<'_, QuickTestReleaseState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn quicktest_release_key() -> egui::Id { egui::Id::unique("w52-quicktest-release") }

fn quicktest_release(ctx: &egui::Context) -> Option<QuickTestRelease> {
    ctx.data(|data| data.get_temp(quicktest_release_key()))
}

fn quicktest_boundary_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("w52-quicktest-release-frame", ctx.viewport_id()))
}

pub(super) fn quicktest_boundary_frame(ctx: &egui::Context) -> bool {
    let key = quicktest_boundary_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|data| data.get_temp::<u64>(key)) == Some(frame)
}

/// Only the old tester-owned batch is retired here. Never reset the global
/// launcher focus/watch or another controller's physical source state.
pub(super) fn retire_quicktest_batch(bp: &mut super::BigPicture, ctx: &egui::Context, source: Option<u32>, fallback: Option<client::pads::FallbackQuickTestStamp>) {
    if let Some(release) = quicktest_release(ctx) { release.lock().retire_with_fallback(source, fallback); }
    let key = quicktest_boundary_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| data.insert_temp(key, frame));
    clear_quicktest_frame_input(bp, ctx);
    ctx.request_repaint();
}

pub(super) fn clear_quicktest_frame_input(bp: &mut super::BigPicture, ctx: &egui::Context) {
    bp.queued.clear();
    bp.pointer_hint = None;
    bp.flash = None;
    bp.modal_keys.clear();
    bp.handoff_tap = None;
    bp.guide_zoom = Default::default();
    menu_chords::set_guide_sheet(ctx, &mut bp.guide_chord_sheet, &mut bp.guide_chord_visit,
        bp.page_focus_epoch, Some(false));
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.osk.cancel_confirm();
    bp.osk.set_launcher_osk_x_down(false);
    bp.osk.update_touchpads(Default::default(), false);
    super::observe_quick_chat_confirm_down(ctx, false);
    ctx.stop_dragging();
    ctx.input_mut(|i| {
        i.events.retain(|e| matches!(e, egui::Event::WindowFocused(_)));
        i.raw.events.retain(|e| matches!(e, egui::Event::WindowFocused(_)));
        i.pointer = Default::default();
    });
}

pub(super) fn quicktest_current_event(ctx: &egui::Context, event: PadEvent) -> Option<PadEvent> {
    match event {
        PadEvent::QuickTestStamped(epoch, inner) => {
            let gate = quicktest_release(ctx)?;
            let current = gate.lock().epoch == epoch;
            // Only actual producer envelopes can arrive here; never interpret
            // a nested envelope or convert an old event into a new action.
            (current && !matches!(&*inner, PadEvent::QuickTestStamped(..))).then_some(*inner)
        }
        other => Some(other),
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn rebaseline_quicktest_sources(
    held: &mut HashMap<u32, HeldDirections>,
    pending: &std::collections::BTreeSet<u32>,
    raw: Option<&client::LauncherPadFrame>,
) {
    for &source in pending {
        let sample = raw.and_then(|frame| frame.pads.iter().find(|p| p.id == source).copied());
        if let Some(state) = held.get_mut(&source) {
            if raw.is_none() || sample.is_some() {
                state.rebaseline(sample.unwrap_or(state.last_raw));
            }
        }
        // Absent sources are left for the existing inventory transition.
        // Its first-sample admission below baselines only a matching id.
    }
}

// Retire only a producer-verified fallback source. Queue order alone cannot
// prove that an already enqueued raw frame is newer than the exit observation.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn rebaseline_quicktest_fallbacks(
    held: &mut HashMap<u32, HeldDirections>,
    fences: &mut HashMap<u32, client::pads::FallbackQuickTestStamp>,
    pending: &[client::pads::FallbackQuickTestStamp],
    mut current: impl FnMut(client::pads::FallbackQuickTestStamp) -> Option<client::LauncherPadSample>,
) -> std::collections::BTreeSet<u32> {
    let mut retired = std::collections::BTreeSet::new();
    for &proof in pending {
        let id = proof.launcher_id();
        let fresh = current(proof).filter(|sample| sample.id == id && sample.fallback_quicktest
            .is_some_and(|stamp| stamp.at_or_after(proof)));
        let baseline = fresh.or_else(|| held.get(&id).map(|state| state.last_raw)
            .filter(|sample| sample.fallback_quicktest.is_some_and(|stamp| stamp.same_source(proof))));
        let Some(sample) = baseline else { continue; };
        let Some(stamp) = sample.fallback_quicktest else { continue; };
        // A fresh observation may supply actual levels. If it expired, the
        // exact old state is only cancelled/masked, never declared released.
        // Neither an old stamp nor a numeric id can baseline a replacement.
        if fresh.is_some() {
            held.entry(id).or_default().rebaseline(sample);
        } else if let Some(state) = held.get_mut(&id) {
            state.rebaseline(sample);
        }
        if fences.len() >= 64 && !fences.contains_key(&id) {
            fences.retain(|_, old| current(*old).is_some());
        }
        if fences.len() < 64 || fences.contains_key(&id) { fences.insert(id, stamp); }
        retired.insert(id);
    }
    retired
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn retire_queued_fallback_frames(
    fences: &mut HashMap<u32, client::pads::FallbackQuickTestStamp>,
    frame: &mut client::LauncherPadFrame,
    mut current: impl FnMut(client::pads::FallbackQuickTestStamp) -> Option<client::LauncherPadSample>,
) {
    frame.pads.retain(|sample| {
        let Some(&bound) = fences.get(&sample.id) else { return true; };
        let stamp = sample.fallback_quicktest;
        let bound_current = current(bound).is_some();
        let same_source = stamp.map(|stamp| stamp.same_source(bound));
        let accept = fallback_frame_admits(same_source, stamp.is_some_and(|stamp| stamp.at_or_after(bound)),
            bound_current, same_source == Some(false) && !bound_current
                && stamp.is_some_and(|stamp| current(stamp).is_some()));
        if accept { fences.remove(&sample.id); }
        accept
    });
}

// None is not a release observation. A currently proven bound source can
// reject its unproven queued same-id frame; once its producer is gone the
// unrelated untagged native route retains its own original admission.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn fallback_frame_admits(same_source: Option<bool>, at_or_after: bool, bound_current: bool,
    replacement_current: bool) -> bool {
    match same_source {
        None => !bound_current,
        Some(true) => at_or_after && bound_current,
        Some(false) => !bound_current && replacement_current,
    }
}

#[cfg(test)]
#[test]
fn w52_quicktest_fallback_queue_requires_exact_live_or_new_source_observation() {
    assert!(!fallback_frame_admits(None, false, true, false));
    assert!(!fallback_frame_admits(Some(true), false, true, false));
    assert!(fallback_frame_admits(Some(true), true, true, false));
    assert!(!fallback_frame_admits(Some(true), true, false, false));
    assert!(!fallback_frame_admits(Some(false), false, true, true));
    assert!(!fallback_frame_admits(Some(false), false, false, false));
    assert!(fallback_frame_admits(Some(false), false, false, true));
    assert!(fallback_frame_admits(None, false, false, false));
}

/// Start reading controllers from Aurora's unified SDL3 host service.
/// Each press wakes the UI.
pub fn spawn(ctx: egui::Context) -> mpsc::Receiver<PadEvent> {
    let (tx, rx) = mpsc::channel();
    ctx.data_mut(|data| {
        data.insert_temp(qam_fps_pad_key(), QamFpsPadInput::default());
        data.insert_temp(quicktest_release_key(), QuickTestRelease::default());
        data.insert_temp(capture_pad_key(), CapturePadMark::default());
    });
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let frames = {
        ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, PadFocus::default()));
        let input = ctx.data(|d| d.get_temp::<Input>(egui::Id::NULL));
        if let Some(input) = &input {
            let route = SharedRoute::new(std::sync::Mutex::new(PadRoute {
                input: input.clone(),
                stamp: InputStamp::default(),
                tx: tx.clone(),
                pending: None,
            }));
            ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, route));
        }
        let output = Input::output_gate(&ctx);
        client::pads::subscribe_launcher_pads_with_stamp(move || match (&input, &output) {
            (Some(input), Some(output)) => output.capture(input),
            (Some(input), None) => input.stamp(),
            (None, _) => InputStamp::default(),
        })
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let frames = client::subscribe_launcher_pads();
    let spawned = std::thread::Builder::new().name("gamepads".into()).spawn(move || read_pads(frames, tx, ctx));
    if let Err(e) = spawned {
        tracing::warn!("controllers: {e}");
    }
    rx
}

/// The controller settings, read by the thread that translates pad frames.
static SWAP_AB: AtomicBool = AtomicBool::new(false);
static REPEAT_LEVEL: AtomicU8 = AtomicU8::new(1);
static STICK_LEVEL: AtomicU8 = AtomicU8::new(1);

/// Physical A/B legends must use the same mapping as the pad reader.
pub(super) fn swapped_ab() -> bool {
    SWAP_AB.load(Ordering::Acquire)
}

/// Apply the controller settings.
pub fn tune(swap_ab: bool, repeat: u8, stick: u8) {
    SWAP_AB.store(swap_ab, Ordering::Release);
    REPEAT_LEVEL.store(repeat, Ordering::Release);
    STICK_LEVEL.store(stick, Ordering::Release);
}

/// The saved repeat tier may predate the current UI. Unknown values retain
/// the runtime's historical Normal cadence without rewriting preferences.
pub(super) fn effective_repeat_level(level: u8) -> u8 {
    match level {
        0 | 1 | 2 => level,
        _ => 1,
    }
}

/// A held direction repeats like a held key: once immediately (<1 frame),
/// then after a comfortable initial pause, smoothly accelerating down to a
/// clamped fast-scroll cadence. (First repeat, base repeat) for slow, normal,
/// and fast.
fn repeat_times(level: u8) -> (Duration, Duration) {
    let (first, every) = match effective_repeat_level(level) {
        0 => (480, 180),
        2 => (260, 68),
        _ => (350, 110),
    };
    (Duration::from_millis(first), Duration::from_millis(every))
}

/// Minimum repeat interval during sustained fast-scroll acceleration.
/// Clamped so 60–120 Hz UI frames stay readable without runaway skips across
/// large libraries (13,569+ games).
const FAST_REPEAT_FLOOR: Duration = Duration::from_millis(32);

/// Fastest repeat interval allowed for a given base `repeat` duration,
/// preserving slow > normal > fast ordering and never exceeding `repeat`.
fn repeat_floor(repeat: Duration) -> Duration {
    let repeat_ms = repeat.as_millis().min(u64::MAX as u128) as u64;
    let floor_ms = (repeat_ms / 3)
        .max(FAST_REPEAT_FLOOR.as_millis() as u64)
        .min(repeat_ms);
    Duration::from_millis(floor_ms)
}

/// Compute the repeat interval after `repeats_fired` repeats in a continuous
/// hold. Repeat 0 keeps the full base `repeat` cadence so short holds never
/// double-skip; subsequent repeats smoothly accelerate (~12.5% faster per
/// step) down to `repeat_floor(repeat)`.
fn accelerated_repeat(repeat: Duration, repeats_fired: u16) -> Duration {
    let floor = repeat_floor(repeat);
    let mut ms = repeat.as_millis().min(u64::MAX as u128) as u64;
    let floor_ms = floor.as_millis().min(u64::MAX as u128) as u64;
    for _ in 0..repeats_fired.min(16) {
        if ms <= floor_ms {
            break;
        }
        ms = ((ms * 7) / 8).max(floor_ms);
    }
    Duration::from_millis(ms)
}

/// Presses that cross a screen, focus, or overlay boundary (confirm, back,
/// Guide/Start menu, Quick Access, OSK) and must cancel any active repeat so
/// no ghost repeat fires after closing QAM/Menu/OSK.
fn is_repeat_boundary(press: Press) -> bool {
    matches!(
        press,
        Press::A
            | Press::B
            | Press::Guide
            | Press::Start
            | Press::QuickAccess
            | Press::ToggleOsk
    )
}

/// How far the stick goes to start a move, and to end it (with a gap so a
/// stick near the edge doesn't flicker), for low, normal and high sensitivity.
fn stick_edges(level: u8) -> (f32, f32) {
    match level {
        0 => (0.72, 0.5),
        2 => (0.4, 0.25),
        _ => (0.55, 0.35),
    }
}

/// What a face or menu button bit means. `swap`: for pads with A and B the other
/// way round, the right button confirms and the bottom one goes back.
fn button_press(bit: u16, swap: bool) -> Option<Press> {
    Some(match bit {
        BTN_A if swap => Press::B,
        BTN_B if swap => Press::A,
        BTN_A => Press::A,
        BTN_B => Press::B,
        BTN_X => Press::X,
        BTN_Y => Press::Y,
        BTN_LB => Press::Lb,
        BTN_RB => Press::Rb,
        BTN_LSTICK => Press::L3,
        BTN_RSTICK => Press::R3,
        BTN_START => Press::Start,
        BTN_BACK => Press::Select,
        BTN_GUIDE => Press::Guide,
        _ => return None,
    })
}

const TRACKED_BUTTONS: [u16; 11] = [
    BTN_GUIDE,
    BTN_A,
    BTN_B,
    BTN_X,
    BTN_Y,
    BTN_LB,
    BTN_RB,
    BTN_LSTICK,
    BTN_RSTICK,
    BTN_START,
    BTN_BACK,
];

// Parallel evidence for the ROOT Steam QAM FPS rail only. Keep the ordinary
// Press::Move stream (including repeats) unchanged for every existing consumer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QamFpsPadHold { source: u32, generation: u64, dir: Dir }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QamFpsPadTick {
    pub(super) hold: QamFpsPadHold,
    pub(super) fresh: bool,
    began_under: Option<(egui::Id, u64)>,
}

#[derive(Default)]
struct QamFpsRawPad {
    stick: [bool; 2],
    down: [bool; 2],
    tick: Option<QamFpsPadTick>,
}

impl QamFpsRawPad {
    fn observe(&mut self, sample: &client::LauncherPadSample, generation: &mut u64,
        active: bool, scope: Option<(egui::Id, u64)>)
    {
        let (on, off) = stick_edges(STICK_LEVEL.load(Ordering::Relaxed));
        for (i, x) in [-sample.lx, sample.lx].into_iter().enumerate() {
            self.stick[i] = x > if self.stick[i] { off } else { on };
        }
        let before = self.down;
        self.down = [
            sample.buttons & BTN_DPAD_LEFT != 0 || self.stick[0],
            sample.buttons & BTN_DPAD_RIGHT != 0 || self.stick[1],
        ];
        // Becoming unopposed is not a press if this direction was already
        // held. Nor can an axis/D-pad priority change reset the raw hold.
        self.tick = match self.down {
            [true, false] if active => self.edge(0, Dir::Left, before, sample.id, generation, scope),
            [false, true] if active => self.edge(1, Dir::Right, before, sample.id, generation, scope),
            _ => None,
        };
    }

    fn edge(&self, i: usize, dir: Dir, before: [bool; 2], source: u32,
        generation: &mut u64, scope: Option<(egui::Id, u64)>) -> Option<QamFpsPadTick>
    {
        if before[i] {
            return self.tick.filter(|tick| tick.hold.dir == dir);
        }
        *generation = generation.checked_add(1)?;
        Some(QamFpsPadTick {
            hold: QamFpsPadHold { source, generation: *generation, dir },
            fresh: true, began_under: scope,
        })
    }
}

// This envelope is deliberately separate from Press: every non-FPS owner
// keeps the ordinary navigation stream without needing to interpret a lease.
#[derive(Clone, Copy)]
pub struct QamFpsMoveReceipt {
    target: Option<(egui::Id, u64)>,
    scope: Option<(egui::Id, u64)>,
    tick: Option<QamFpsPadTick>,
}

#[derive(Default)]
struct QamFpsPadInbox {
    target: Option<(egui::Id, u64)>,
    scope: Option<(egui::Id, u64)>,
    generation: u64,
    tick: Option<QamFpsPadTick>,
    ambiguous: bool,
}

impl QamFpsPadInbox {
    fn paint(&mut self, target: Option<(egui::Id, u64)>) {
        if self.target != target {
            let continuous = self.target.zip(target).is_some_and(|((a, frame), (b, next))| {
                a == b && frame.checked_add(1) == Some(next)
            });
            if !continuous {
                // A same-frame retire/repaint is also a new lease, even if
                // the owner/paint frame pair happens to be identical.
                self.scope = target.and_then(|(id, _)| {
                    self.generation = self.generation.checked_add(1)?;
                    Some((id, self.generation))
                });
            }
            self.target = target;
            self.tick = None;
            self.ambiguous = false;
        }
    }

    fn packet(&self, tick: Option<QamFpsPadTick>) -> QamFpsMoveReceipt {
        QamFpsMoveReceipt { target: self.target, scope: self.scope, tick }
    }

    fn begin_drain(&mut self, already_queued_horizontal: bool) {
        // An uncleared Move from an older root drain cannot borrow a newer
        // envelope. Normal focus/OSK navigation still receives the Move.
        self.tick = None;
        self.ambiguous = already_queued_horizontal;
    }

    fn receive(&mut self, receipt: Option<QamFpsMoveReceipt>) {
        if self.target.is_none() || self.scope.is_none() || self.ambiguous { return; }
        // A real edge sent after last frame's root drain may arrive on the
        // next consecutive paint of the same rail. Keep that unchanged lease,
        // not an exact frame equality that would lose the edge forever and
        // break an ordinary held direction. A scope interruption is distinct.
        let next = receipt.filter(|r| r.scope == self.scope
            && r.target.zip(self.target).is_some_and(|((old, sent), (current, painted))|
                old == current && sent <= painted))
            .and_then(|r| r.tick)
            .filter(|tick| tick.began_under == self.scope);
        self.tick = match (self.tick, next) {
            (None, Some(next)) => Some(next),
            (Some(old), Some(mut next)) if old.hold == next.hold => {
                next.fresh |= old.fresh;
                Some(next)
            }
            _ => { self.ambiguous = true; None }
        };
    }

    fn take(&mut self, target: (egui::Id, u64), dir: Dir) -> Option<QamFpsPadTick> {
        if self.target != Some(target) { return None; }
        self.tick.take().filter(|tick| !self.ambiguous && tick.hold.dir == dir)
    }
}

#[derive(Clone, Default)]
struct QamFpsPadInput(std::sync::Arc<std::sync::Mutex<QamFpsPadInbox>>);

impl QamFpsPadInput {
    fn lock(&self) -> std::sync::MutexGuard<'_, QamFpsPadInbox> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn qam_fps_pad_key() -> egui::Id { egui::Id::unique("w46-root-qam-fps-pad") }

fn qam_fps_pad_input(ctx: &egui::Context) -> Option<QamFpsPadInput> {
    ctx.data(|data| data.get_temp(qam_fps_pad_key()))
}

pub(super) fn paint_qam_fps_pad(ctx: &egui::Context, target: Option<(egui::Id, u64)>) {
    if let Some(input) = qam_fps_pad_input(ctx) {
        input.lock().paint(target);
    }
}

pub(super) fn begin_qam_fps_pad_drain(ctx: &egui::Context, already_queued_horizontal: bool) {
    if let Some(input) = qam_fps_pad_input(ctx) {
        input.lock().begin_drain(already_queued_horizontal);
    }
}

pub(super) fn receive_qam_fps_pad(ctx: &egui::Context, receipt: Option<QamFpsMoveReceipt>) {
    if let Some(input) = qam_fps_pad_input(ctx) {
        input.lock().receive(receipt);
    }
}

pub(super) fn take_qam_fps_pad(ctx: &egui::Context, owner: egui::Id, frame: u64, dir: Dir)
    -> Option<QamFpsPadTick>
{
    let input = qam_fps_pad_input(ctx)?;
    let tick = input.lock().take((owner, frame), dir);
    tick
}

#[cfg(test)]
pub(super) fn qam_fps_test_sender(ctx: &egui::Context)
    -> impl FnMut(&client::LauncherPadSample, bool) + use<>
{
    let input = QamFpsPadInput::default();
    ctx.data_mut(|data| data.insert_temp(qam_fps_pad_key(), input.clone()));
    let mut raw = QamFpsRawPad::default();
    let mut generation = 0;
    move |sample, send| {
        let mut inbox = input.lock();
        raw.observe(sample, &mut generation, true, inbox.scope);
        if send {
            let packet = inbox.packet(raw.tick);
            inbox.receive(Some(packet));
        }
        if let Some(tick) = &mut raw.tick { tick.fresh = false; }
    }
}

#[cfg(test)]
#[test]
fn w48_root_fps_proof_is_received_with_exact_event_not_latest_send() {
    let mut inbox = QamFpsPadInbox::default();
    let mut raw = QamFpsRawPad::default();
    let mut generation = 0;
    let rail = egui::Id::new("fps");
    let sample = |buttons| client::LauncherPadSample { id: 7, buttons, ..Default::default() };
    inbox.paint(Some((rail, 10)));
    raw.observe(&sample(BTN_DPAD_RIGHT), &mut generation, true, inbox.scope);
    let old = inbox.packet(raw.tick);
    let (tx, rx) = mpsc::channel();
    tx.send(PadEvent::NavigationMove { dir: Dir::Right, source: 1, repeated: false, fps: Some(old), hold: None }).unwrap();

    // The old Move is still queued. New scope receives a real fresh edge
    // *after* the UI's collection of the old event. Sending it cannot make
    // the old receipt usable or pre-authorize next-frame editing.
    inbox.paint(None);
    inbox.paint(Some((rail, 11)));
    inbox.begin_drain(false);
    let drained = rx.try_recv().unwrap();
    raw.observe(&sample(0), &mut generation, true, inbox.scope);
    raw.observe(&sample(BTN_DPAD_RIGHT), &mut generation, true, inbox.scope);
    let fresh = inbox.packet(raw.tick);
    tx.send(PadEvent::NavigationMove { dir: Dir::Right, source: 1, repeated: false, fps: Some(fresh), hold: None }).unwrap();
    assert!(inbox.take((rail, 11), Dir::Right).is_none());
    let PadEvent::NavigationMove { dir: Dir::Right, fps: Some(old), .. } = drained else { panic!() };
    inbox.receive(Some(old));
    assert!(inbox.take((rail, 11), Dir::Right).is_none());

    // Only actually dequeuing the next event under the same certified rail
    // can authorize a fresh hold. The following repeat preserves its identity.
    // An uninterrupted next paint must still accept the legitimately delayed
    // fresh event, rather than require another physical release.
    inbox.paint(Some((rail, 12)));
    inbox.begin_drain(false);
    let PadEvent::NavigationMove { dir: Dir::Right, fps: Some(fresh), .. } = rx.try_recv().unwrap() else { panic!() };
    inbox.receive(Some(fresh));
    let first = inbox.take((rail, 12), Dir::Right).unwrap();
    assert!(first.fresh);
    assert!(inbox.take((rail, 12), Dir::Right).is_none());
    raw.tick.as_mut().unwrap().fresh = false;
    inbox.paint(Some((rail, 13)));
    inbox.begin_drain(false);
    let repeated = inbox.packet(raw.tick);
    inbox.receive(Some(repeated));
    let again = inbox.take((rail, 13), Dir::Right).unwrap();
    assert!(!again.fresh);
    assert_eq!(again.hold, first.hold);

    // Same-frame scope retirement and re-paint must not revive an old packet.
    inbox.paint(None);
    inbox.paint(Some((rail, 13)));
    inbox.begin_drain(false);
    inbox.receive(Some(repeated));
    assert!(inbox.take((rail, 13), Dir::Right).is_none());
    raw.observe(&sample(0), &mut generation, true, inbox.scope);
    raw.observe(&sample(BTN_DPAD_RIGHT), &mut generation, true, inbox.scope);
    let next = inbox.packet(raw.tick);
    inbox.begin_drain(true);
    inbox.receive(Some(next));
    assert!(inbox.take((rail, 13), Dir::Right).is_none(), "old ROOT queue cannot borrow proof");
    inbox.begin_drain(false);
    inbox.receive(None);
    inbox.receive(Some(next));
    assert!(inbox.take((rail, 13), Dir::Right).is_none(), "unwitnessed horizontal Move poisons same drain");
}

#[cfg(test)]
#[test]
fn w46_raw_fps_receipts_distinguish_held_and_rearm_only_on_an_edge() {
    let ctx = egui::Context::default();
    let mut input = qam_fps_test_sender(&ctx);
    let a = egui::Id::new("rail-a");
    let b = egui::Id::new("rail-b");
    let sample = |id, buttons| client::LauncherPadSample { id, buttons, ..Default::default() };
    input(&sample(1, BTN_DPAD_RIGHT), true);
    paint_qam_fps_pad(&ctx, Some((a, 10)));
    input(&sample(1, BTN_DPAD_RIGHT), true);
    assert!(take_qam_fps_pad(&ctx, a, 10, Dir::Right).is_none(),
        "a pre-existing hold has no rail scope, even when navigation timers reset");
    input(&sample(1, 0), false);
    paint_qam_fps_pad(&ctx, Some((a, 11)));
    input(&sample(1, BTN_DPAD_RIGHT), true);
    let fresh = take_qam_fps_pad(&ctx, a, 11, Dir::Right).unwrap();
    assert!(fresh.fresh);
    assert!(take_qam_fps_pad(&ctx, a, 11, Dir::Right).is_none(), "single-use");
    paint_qam_fps_pad(&ctx, Some((a, 12)));
    input(&sample(1, BTN_DPAD_RIGHT), true);
    let held = take_qam_fps_pad(&ctx, a, 12, Dir::Right).unwrap();
    assert!(!held.fresh);
    assert_eq!(held.hold, fresh.hold);
    paint_qam_fps_pad(&ctx, Some((b, 13)));
    input(&sample(1, BTN_DPAD_RIGHT), true);
    assert!(take_qam_fps_pad(&ctx, b, 13, Dir::Right).is_none());
    paint_qam_fps_pad(&ctx, Some((a, 14)));
    input(&sample(1, BTN_DPAD_RIGHT), true);
    assert!(take_qam_fps_pad(&ctx, a, 14, Dir::Right).is_none(), "A → B → A retires the old hold");
    input(&sample(1, BTN_DPAD_LEFT | BTN_DPAD_RIGHT), false);
    input(&sample(1, BTN_DPAD_RIGHT), true);
    assert!(take_qam_fps_pad(&ctx, a, 14, Dir::Right).is_none(), "releasing an opposing direction isn't a new edge");
    input(&sample(1, 0), false);
    paint_qam_fps_pad(&ctx, Some((a, 15)));
    input(&sample(1, BTN_DPAD_LEFT), true);
    let reversed = take_qam_fps_pad(&ctx, a, 15, Dir::Left).unwrap();
    assert!(reversed.fresh);
    assert_ne!(reversed.hold, fresh.hold);
}

#[derive(Default)]
struct HeldDirections {
    fps_raw: QamFpsRawPad,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    last_raw: client::LauncherPadSample,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    blocked: client::LauncherPadSample,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    blocked_magnifier: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    blocked_quick: QuickAlias,
    // Physical RB/View partners, not their remapped standalone actions.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    live_capture_partners: u16,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    retired_capture_partners: u16,
    // One physical Quick Access gesture may migrate between Misc and
    // Guide+South reports. Keep ownership until their joint neutral.
    quick_latched: QuickAlias,
    pending_west: Option<Instant>,
    // An unmodified LB can become a magnifier chord only on this pad.
    pending_lb: Option<Instant>,
    prev_buttons: u16,
    prev_misc: bool,
    dpad: [bool; 4],
    stick: [bool; 4],
    next: [Option<Instant>; 4],
    library_repeat_holds: [Option<LibraryDirectionHold>; 4],
    /// Number of repeats already emitted during the current continuous hold,
    /// used to drive smooth fast-scroll acceleration per direction.
    repeat_count: [u16; 4],
    /// Directions cancelled by an overlay/focus switch that must return to
    /// neutral before arming a fresh move or repeat.
    suppressed_dirs: [bool; 4],
    /// Right stick Y scroll direction (-1 up, 0 neutral, 1 down) and repeat timer.
    scroll_dir: i8,
    next_scroll: Option<Instant>,
    /// Right-stick scroll cancelled by an overlay/focus switch until neutral.
    suppressed_scroll: bool,
    /// Analog trigger latching with hysteresis.
    lt_down: bool,
    rt_down: bool,
    /// Guide button held: Guide + A emits QuickAccess, Guide + X emits ToggleOsk.
    guide_down: bool,
    guide_chorded: bool,
    // Classify the physical release even if its sample is read before the
    // sheet timer ticks or the background route cannot display the sheet.
    guide_tap_until: Option<Instant>,
    /// Deadline after holding Guide for `CHORD_SHEET_HOLD_DELAY` to show the shortcut chord sheet.
    guide_sheet_deadline: Option<Instant>,
    guide_sheet_shown: bool,
    guide_sheet_owner: Option<std::sync::Arc<()>>,
    /// Deterministic Steam Deck Guide chord recognizer (`Guide+LB`, `Guide+B` hold, `Guide+LS`).
    chords: GuideChordRecognizer,
    chord_origin: Option<Instant>,
    guide_b_deadline: Option<Instant>,
    guide_b_bit: Option<u16>,
    // Even an aborted hold is not a bare Guide tap. Keep the existing
    // guide_chorded distinction: a pending hold has not fired an action.
    guide_b_touched: bool,
    guide_ls_dir: i8,
    // The current Guide hold may claim brightness across stick neutral.
    // Its release retires only the displaced analog stick until true neutral.
    guide_ls_owned: bool,
    guide_ls_release_fence: bool,
    next_guide_ls: Option<Instant>,
}

fn quick_partner_mask(swap: bool) -> u16 {
    let confirm = if swap { BTN_B } else { BTN_A };
    confirm | if cfg!(all(target_os = "linux", target_arch = "aarch64")) { BTN_A } else { 0 }
}

/// A physical alias owns its original partner even if A/B exchange changes.
/// Observe all representations until Guide, Misc and every owned partner are
/// jointly neutral on this same pad. A new mapping is not a release.
#[derive(Default, Clone, Copy)]
struct QuickAlias {
    partners: u16,
}
impl QuickAlias {
    fn active(&self) -> bool { self.partners != 0 }
    fn mask(&self, current: u16) -> u16 { self.partners | current }
    fn claim(&mut self, current: u16) { self.partners = self.mask(current); }
    fn retain_until_neutral(&mut self, current: u16, buttons: u16, misc: bool) {
        if !self.active() { return; }
        self.claim(current);
        if !misc && buttons & (BTN_GUIDE | self.partners) == 0 {
            self.partners = 0;
        }
    }
}

const CHORD_SHEET_HOLD_DELAY: Duration = Duration::from_millis(550);
const SCROLL_REPEAT: Duration = Duration::from_millis(65);
const TRIGGER_PRESS_THRESHOLD: f32 = 0.45;
const TRIGGER_RELEASE_THRESHOLD: f32 = 0.20;

// SDL publishes all pads together. A fresh navigation gesture owns the
// repeat timer; a displaced held direction must return to neutral first.
// Never choose by controller name, slot or HashMap iteration order.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Default)]
struct Navigation {
    owner: Option<(bool, std::cmp::Reverse<u32>)>,
    scroll: Option<u32>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Navigation {
    fn update(&mut self, pad: &mut HeldDirections, sample: &client::LauncherPadSample, out: &mut Vec<Press>) {
        self.update_with(pad, sample, out, HeldDirections::update_sample);
    }

    fn update_with(
        &mut self,
        pad: &mut HeldDirections,
        sample: &client::LauncherPadSample,
        out: &mut Vec<Press>,
        update: impl FnOnce(&mut HeldDirections, &client::LauncherPadSample, &mut Vec<Press>),
    ) {
        let previous = pad.prev_buttons;
        let stick_was_idle = !pad.stick.contains(&true);
        let was_vertical = pad.stick[..2].contains(&true);
        let fresh = sample.buttons & !previous & DPAD_BITS;
        let digital = fresh != 0;
        if digital && !stick_was_idle {
            // A D-pad press on a drifting axis still deserves a fresh
            // edge, but rolling the D-pad must not retrigger its old axis.
            pad.next = [None; 4];
            pad.repeat_count = [0; 4];
        }
        let previous_scroll = pad.scroll_dir;
        update(pad, sample, out);
        // Rolling a D-pad across a repeat deadline must not let the old
        // axis overwrite the new direction. For simultaneous edges keep
        // the shell's existing last-direction priority.
        if digital && (sample.buttons & DPAD_BITS).count_ones() > 1 {
            let bits = [BTN_DPAD_UP, BTN_DPAD_DOWN, BTN_DPAD_LEFT, BTN_DPAD_RIGHT];
            if let Some(i) = bits.iter().rposition(|bit| fresh & bit != 0) {
                pad.blocked.buttons |= sample.buttons & DPAD_BITS & !bits[i];
                pad.dpad = [false; 4];
                pad.dpad[i] = true;
            }
        }
        if previous_scroll != pad.scroll_dir {
            // A rapid reversal can skip the neutral sample. Do not inherit
            // the opposite direction's repeat deadline.
            pad.next_scroll = None;
            if pad.scroll_dir != 0 {
                self.scroll = Some(self.scroll.map_or(sample.id, |id| id.min(sample.id)));
            }
        }
        if pad.dpad.contains(&true) && pad.stick.contains(&true) {
            pad.park_stick();
        } else if pad.stick[..2].contains(&true) && pad.stick[2..].contains(&true) {
            // The shell has one focus direction. Resolve diagonals here,
            // rather than allowing the last enumerated axis to always win.
            let (on, off) = stick_edges(STICK_LEVEL.load(Ordering::Relaxed));
            let delta = sample.ly.abs() - sample.lx.abs();
            let vertical = if !stick_was_idle && delta.abs() <= on - off {
                was_vertical
            } else {
                delta > 0.0
            };
            if vertical {
                pad.stick[2..].fill(false);
            } else {
                pad.stick[..2].fill(false);
            }
        }
        if digital || (stick_was_idle && pad.stick.contains(&true)) {
            let candidate = (digital, std::cmp::Reverse(sample.id));
            self.owner = self.owner.max(Some(candidate));
        }
    }

    fn resolve(self, held: &mut HashMap<u32, HeldDirections>, presses: &[Press]) {
        // A repeat scheduled on the old screen must not move the target
        // of a confirm, or select a different row in a freshly opened menu.
        let boundary = presses.iter().copied().any(is_repeat_boundary);
        if self.owner.is_none() && self.scroll.is_none() && !boundary {
            return;
        }
        for (&id, pad) in held {
            if boundary {
                if pad.scroll_dir != 0 {
                    pad.blocked.ry = pad.last_raw.ry;
                }
                if pad.dpad.contains(&true) {
                    pad.blocked.buttons |= pad.last_raw.buttons & DPAD_BITS;
                }
                if pad.stick.contains(&true) {
                    pad.park_stick();
                }
                pad.cancel_repeats();
                continue;
            }
            if pad.scroll_dir != 0 && self.scroll.is_some_and(|owner| owner != id) {
                pad.blocked.ry = pad.last_raw.ry;
                pad.scroll_dir = 0;
                pad.next_scroll = None;
            }
            // The shell receives actions before due() emits a movement.
            // A new edge in that same sample must not move the next screen.
            if self.owner.is_none_or(|(_, owner)| owner.0 == id) {
                continue;
            }
            if pad.dpad.contains(&true) {
                pad.blocked.buttons |= pad.last_raw.buttons & DPAD_BITS;
                pad.dpad = [false; 4];
            }
            if pad.stick.contains(&true) {
                pad.park_stick();
            }
            pad.next = [None; 4];
            pad.repeat_count = [0; 4];
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const DPAD_BITS: u16 = BTN_DPAD_UP | BTN_DPAD_DOWN | BTN_DPAD_LEFT | BTN_DPAD_RIGHT;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const CAPTURE_PARTNERS: u16 = BTN_RB | BTN_BACK;

// Guide is common to both pairs, but each partner can reach neutral independently.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn capture_partners_still_held(partners: u16, buttons: u16) -> u16 {
    if buttons & BTN_GUIDE != 0 { partners } else { partners & buttons }
}

impl HeldDirections {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn park_stick(&mut self) {
        self.blocked.lx = self.last_raw.lx;
        self.blocked.ly = self.last_raw.ly;
        self.stick = [false; 4];
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn baseline(sample: client::LauncherPadSample) -> Self {
        let mut fps_raw = QamFpsRawPad::default();
        fps_raw.observe(&sample, &mut 0, false, None);
        let quick = quick_partner_mask(swapped_ab());
        let mut blocked_quick = QuickAlias::default();
        if sample.misc || sample.buttons & BTN_GUIDE != 0 && sample.buttons & quick != 0 {
            blocked_quick.claim(quick);
        }
        let retired_capture_partners = if sample.buttons & BTN_GUIDE != 0 {
            sample.buttons & CAPTURE_PARTNERS
        } else {
            0
        };
        Self { last_raw: sample, blocked: sample, fps_raw, blocked_quick,
            retired_capture_partners, ..Default::default() }
    }

    // Keep already observed transactions across an input/focus epoch change.
    // The raw tail alone may no longer expose a complete chord.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn rebaseline(&mut self, sample: client::LauncherPadSample) {
        let retired_quick = self.quick_latched.partners | self.blocked_quick.partners;
        let retired_capture = self.live_capture_partners | self.retired_capture_partners;
        *self = Self::baseline(sample);
        self.retired_capture_partners |= capture_partners_still_held(retired_capture, sample.buttons);
        if retired_quick != 0 {
            self.blocked_quick.claim(retired_quick);
            self.blocked_quick.retain_until_neutral(quick_partner_mask(swapped_ab()), sample.buttons, sample.misc);
        }
    }

    // A held button at wake is not a new press. Release each control
    // independently, so a drifting axis cannot prevent using Back.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn suppress_held(&mut self, sample: &mut client::LauncherPadSample) {
        self.last_raw = *sample;
        let blocked = &mut self.blocked;
        // A live chord uses the normal Guide hold and its edge deduplication.
        // Once Guide lifts, its remaining physical partner is a retired tail,
        // not a new modifier or standalone edge. Rebaseline can retire it earlier.
        let raw_guide = sample.buttons & BTN_GUIDE != 0;
        if !raw_guide {
            self.retired_capture_partners |= std::mem::take(&mut self.live_capture_partners);
        }
        self.retired_capture_partners =
            capture_partners_still_held(self.retired_capture_partners, sample.buttons);
        let down = sample.buttons & CAPTURE_PARTNERS;
        if raw_guide && (self.retired_capture_partners != 0
            || blocked.buttons & (BTN_GUIDE | down) != 0)
        {
            // Either half may have been blocked first. Remember the actual
            // overlapping partners, even across alternating reports.
            self.retired_capture_partners |= down;
        }
        if self.retired_capture_partners != 0 {
            blocked.buttons |= sample.buttons & (BTN_GUIDE | self.retired_capture_partners);
            // A concurrently live Guide may now get a filtered release.
            self.guide_chorded |= self.guide_down;
        }

        // Hotplug can expose the same held shortcut first as Misc and
        // then as Guide+South (or vice versa). Carry the block across
        // overlapping reports on this pad only, before clearing old bits.
        // A reconnect can report a held partner before Guide. After seeing
        // both halves of the retired magnifier chord, even alternating
        // single-button reports need a joint release on this pad.
        const MAGNIFIER: u16 = BTN_GUIDE | BTN_LB;
        let quick = quick_partner_mask(swapped_ab());
        if self.blocked_quick.active() {
            blocked.buttons |= sample.buttons & (BTN_GUIDE | self.blocked_quick.mask(quick));
            blocked.misc |= sample.misc;
            self.blocked_quick.retain_until_neutral(quick, sample.buttons, sample.misc);
        } else if (blocked.misc || blocked.buttons & BTN_GUIDE != 0)
            && (sample.misc || sample.buttons & BTN_GUIDE != 0 && sample.buttons & quick != 0)
        {
            self.blocked_quick.claim(quick);
        }
        if self.blocked_magnifier {
            blocked.buttons |= sample.buttons & MAGNIFIER;
        }
        // Keep independent Guide taps and newly pressed partners usable.
        if sample.buttons & BTN_GUIDE != 0 && blocked.buttons & (BTN_A | BTN_B | BTN_X | BTN_LB) != 0 {
            let partners = BTN_A | BTN_X | BTN_LB | if SWAP_AB.load(Ordering::Relaxed) { BTN_B } else { 0 };
            let down = sample.buttons & partners;
            if down != 0 && down & !blocked.buttons == 0 {
                blocked.buttons = (blocked.buttons & sample.buttons) | BTN_GUIDE;
                self.guide_down = false;
                self.guide_tap_until = None;
                self.guide_sheet_deadline = None;
                self.guide_sheet_shown = false;
            }
        }

        if blocked.misc || blocked.buttons & BTN_GUIDE != 0 {
            let confirm = if SWAP_AB.load(Ordering::Relaxed) { BTN_B } else { BTN_A };
            let quick = BTN_A | confirm;
            if blocked.misc && sample.buttons & BTN_GUIDE != 0 && sample.buttons & quick != 0 {
                blocked.buttons |= BTN_GUIDE;
                // Guide may have arrived a frame before its chord partner.
                self.guide_down = false;
                self.guide_tap_until = None;
                self.guide_sheet_deadline = None;
                self.guide_sheet_shown = false;
            }
            if blocked.buttons & BTN_GUIDE != 0 {
                // Never turn an invalidated Guide chord into a bare A, X or LB.
                // Each partner must be released even if Guide lifts first.
                blocked.buttons |= sample.buttons & (quick | BTN_X | BTN_LB);
                if blocked.buttons & quick != 0 {
                    blocked.misc |= sample.misc;
                }
            }
        }
        self.blocked_magnifier = sample.buttons & MAGNIFIER != 0
            && (self.blocked_magnifier || blocked.buttons & MAGNIFIER == MAGNIFIER);

        // Another retired shortcut above may also have masked Guide in
        // this sample. A simultaneous RB/View must not become a bare edge.
        if raw_guide && blocked.buttons & BTN_GUIDE != 0 {
            self.retired_capture_partners |= down;
            blocked.buttons |= down;
        }

        blocked.buttons &= sample.buttons;
        sample.buttons &= !blocked.buttons;
        blocked.misc &= sample.misc;
        sample.misc &= !blocked.misc;
        let (_, off) = stick_edges(STICK_LEVEL.load(Ordering::Relaxed));
        // One physical stick can rotate across axes without returning to
        // center. Match the tester release barrier while leaving Back usable.
        if blocked.lx.abs().max(blocked.ly.abs()) > off && sample.lx.abs().max(sample.ly.abs()) > off {
            (sample.lx, sample.ly) = (0.0, 0.0);
        } else {
            (blocked.lx, blocked.ly) = (0.0, 0.0);
        }
        for (old, current, threshold) in [
            (&mut blocked.ry, &mut sample.ry, 0.25),
            (&mut blocked.lt, &mut sample.lt, TRIGGER_RELEASE_THRESHOLD),
            (&mut blocked.rt, &mut sample.rt, TRIGGER_RELEASE_THRESHOLD),
        ] {
            if old.abs() <= threshold || current.abs() <= threshold {
                *old = 0.0;
            } else {
                *current = 0.0;
            }
        }
        for (old, current) in blocked.touchpads.iter_mut().zip(&mut sample.touchpads) {
            if !current.down && !current.click {
                *old = Default::default();
            } else if old.down || old.click {
                *current = Default::default();
            }
        }
    }

    /// Cancel all pending directional and scroll repeats (e.g. on focus or
    /// overlay switch such as opening/closing QAM, Menu, or OSK). Any
    /// currently held direction or scroll axis is latched as suppressed
    /// until it returns to neutral so no ghost repeat fires on the new screen.
    fn cancel_repeats(&mut self) {
        self.pending_west = None;
        // A soft navigation boundary is not a retirement of an unrelated
        // pad's LB edge. True source/epoch changes rebuild HeldDirections.
        for i in 0..4 {
            if self.dpad[i] || self.stick[i] {
                self.suppressed_dirs[i] = true;
            }
        }
        if self.scroll_dir != 0 {
            self.suppressed_scroll = true;
        }
        self.dpad = [false; 4];
        self.stick = [false; 4];
        self.next = [None; 4];
        self.repeat_count = [0; 4];
        self.scroll_dir = 0;
        self.next_scroll = None;
    }

    fn update_sample(&mut self, sample: &client::LauncherPadSample, out: &mut Vec<Press>) {
        self.update_sample_with_swap(sample, out, swapped_ab());
    }

    fn update_sample_with_swap(&mut self, sample: &client::LauncherPadSample, out: &mut Vec<Press>, swap: bool) {
        self.update_sample_with_swap_at(sample, out, swap, Instant::now());
    }

    fn update_sample_with_swap_at(&mut self, sample: &client::LauncherPadSample, out: &mut Vec<Press>, swap: bool, now: Instant) {
        let start = out.len();
        let consumed_guide = self.guide_down && (self.guide_chorded || self.guide_b_touched);
        let quick = quick_partner_mask(swap);
        // A changed swap policy cannot reassign a pending physical hold.
        if self.guide_b_bit.is_some_and(|bit| button_press(bit, swap) != Some(Press::B)
            || quick & bit != 0 || sample.buttons & (BTN_GUIDE | bit) != (BTN_GUIDE | bit))
        {
            self.guide_b_deadline = None;
            self.guide_b_bit = None;
            let now_ms = self.chord_now_ms(now);
            let _ = self.chords.on_button(GamepadButton::B, false, now_ms);
        }
        // Classify an expired standalone press before a newer Guide edge,
        // regardless of whether the sample or timer was serviced first.
        self.flush_standalone_chord_partners(now, out);
        // Button edges (Guide processed first so Guide+A / Guide+X chording works in one frame).
        let changed = self.prev_buttons ^ sample.buttons;
        if changed != 0 {
            for bit in TRACKED_BUTTONS {
                if changed & bit != 0 {
                    if let Some(p) = self.update_button(bit, sample.buttons, sample.misc, swap, now) {
                        out.push(p);
                    }
                }
            }
            self.prev_buttons = sample.buttons;
        }
        // Treat the dedicated and chord reports as one per-device gesture,
        // including staggered releases and a report changing representation
        // without joint neutral. Do not touch earlier presses from other pads.
        let chord_quick = out[start..].contains(&Press::QuickAccess);
        let misc_edge = sample.misc && !self.prev_misc;
        if self.quick_latched.active() {
            if let Some(at) = out[start..].iter().position(|p| *p == Press::QuickAccess) {
                out.remove(start + at);
            }
        } else if chord_quick {
            self.quick_latched.claim(quick);
        } else if misc_edge {
            // A still-live other Guide chord owns the hold; otherwise Misc
            // supersedes a bare Guide release in this same ambiguous sample.
            if !consumed_guide && !(self.guide_down && (self.guide_chorded || self.guide_b_touched)) {
                if let Some(at) = out[start..].iter().position(|p| *p == Press::Guide) {
                    out.remove(start + at);
                }
                out.push(Press::QuickAccess);
            }
            self.quick_latched.claim(quick);
        }
        if self.quick_latched.active() && self.guide_down {
            self.guide_chorded = true;
            self.guide_sheet_deadline = None;
            self.guide_sheet_shown = false;
        }
        self.quick_latched.retain_until_neutral(quick, sample.buttons, sample.misc);
        self.prev_misc = sample.misc;

        // D-pad.
        let raw_dpad = [
            sample.buttons & BTN_DPAD_UP != 0,
            sample.buttons & BTN_DPAD_DOWN != 0,
            sample.buttons & BTN_DPAD_LEFT != 0,
            sample.buttons & BTN_DPAD_RIGHT != 0,
        ];

        // Left stick (+Y is up).
        let (on, off) = stick_edges(STICK_LEVEL.load(Ordering::Relaxed));
        let mut raw_stick = [
            sample.ly > if self.stick[0] || self.suppressed_dirs[0] { off } else { on },
            -sample.ly > if self.stick[1] || self.suppressed_dirs[1] { off } else { on },
            -sample.lx > if self.stick[2] || self.suppressed_dirs[2] { off } else { on },
            sample.lx > if self.stick[3] || self.suppressed_dirs[3] { off } else { on },
        ];
        // Guide + Left Stick vertical adjusts brightness without moving UI focus.
        // A held analog tail after Guide lifts is still the old brightness
        // gesture, not a new navigation edge. D-pad remains independent.
        let stick_neutral = sample.lx.abs() <= off && sample.ly.abs() <= off;
        if !self.guide_down && self.guide_ls_owned {
            self.guide_ls_owned = false;
            self.guide_ls_release_fence = true;
        }
        if self.guide_ls_release_fence && stick_neutral {
            self.guide_ls_release_fence = false;
        }
        if self.guide_ls_release_fence {
            raw_stick = [false; 4];
        }
        if self.guide_down && !self.guide_ls_release_fence {
            let ls_dir = if sample.ly > if self.guide_ls_dir == 1 { off } else { on } {
                1
            } else if -sample.ly > if self.guide_ls_dir == -1 { off } else { on } {
                -1
            } else {
                0
            };
            if ls_dir != 0 || self.guide_ls_owned {
                raw_stick = [false; 4];
            }
            if ls_dir != 0 && (!self.guide_chorded || self.guide_ls_owned) {
                self.guide_chorded = true;
                self.guide_ls_owned = true;
                self.guide_sheet_deadline = None;
                self.guide_sheet_shown = false;
                if self.guide_ls_dir != ls_dir {
                    let now_ms = self.chord_now_ms(now);
                    self.release_guide_ls(now_ms);
                    self.guide_ls_dir = ls_dir;
                    let btn = if ls_dir > 0 { GamepadButton::DpadUp } else { GamepadButton::DpadDown };
                    let _ = self.chords.on_button(btn, true, now_ms);
                    out.push(Press::BrightnessStep(ls_dir));
                }
            } else if self.guide_ls_dir != 0 {
                let now_ms = self.chord_now_ms(now);
                self.release_guide_ls(now_ms);
            }
        } else if self.guide_ls_dir != 0 {
            let now_ms = self.chord_now_ms(now);
            self.release_guide_ls(now_ms);
        }

        if self.guide_chorded {
            self.guide_b_deadline = None;
            if self.guide_b_bit.take().is_some() {
                let now_ms = self.chord_now_ms(now);
                let _ = self.chords.on_button(GamepadButton::B, false, now_ms);
            }
        }

        for i in 0..4 {
            if self.suppressed_dirs[i] {
                if !raw_dpad[i] && !raw_stick[i] {
                    self.suppressed_dirs[i] = false;
                } else {
                    self.dpad[i] = false;
                    self.stick[i] = false;
                    self.next[i] = None;
                    self.repeat_count[i] = 0;
                    continue;
                }
            }
            self.dpad[i] = raw_dpad[i];
            self.stick[i] = raw_stick[i];
            if !self.dpad[i] && !self.stick[i] {
                self.next[i] = None;
                self.repeat_count[i] = 0;
            }
        }

        // Right stick vertical scroll (+Y is up, negative scrolls down).
        let prev = self.scroll_dir;
        let (son, soff) = (0.45, 0.25);
        let raw_scroll = if sample.ry < -if prev == 1 || self.suppressed_scroll { soff } else { son } {
            1
        } else if sample.ry > if prev == -1 || self.suppressed_scroll { soff } else { son } {
            -1
        } else {
            0
        };
        if self.suppressed_scroll {
            if raw_scroll == 0 {
                self.suppressed_scroll = false;
            }
            self.scroll_dir = 0;
            self.next_scroll = None;
        } else {
            self.scroll_dir = raw_scroll;
            if prev != self.scroll_dir {
                // Clear repeat deadline on release or rapid reversal so the new
                // direction responds immediately without inheriting the old timer.
                self.next_scroll = None;
            }
        }

        // Analog triggers.
        let was_lt = self.lt_down;
        self.lt_down = sample.lt > if was_lt { TRIGGER_RELEASE_THRESHOLD } else { TRIGGER_PRESS_THRESHOLD };
        if self.lt_down && !was_lt {
            out.push(Press::Lt);
        }
        let was_rt = self.rt_down;
        self.rt_down = sample.rt > if was_rt { TRIGGER_RELEASE_THRESHOLD } else { TRIGGER_PRESS_THRESHOLD };
        if self.rt_down && !was_rt {
            out.push(Press::Rt);
        }
    }

    fn chord_now_ms(&mut self, now: Instant) -> u64 {
        let origin = *self.chord_origin.get_or_insert(now);
        u64::try_from(now.saturating_duration_since(origin).as_millis()).unwrap_or(u64::MAX)
    }

    fn release_guide_ls(&mut self, now_ms: u64) {
        let prev = std::mem::take(&mut self.guide_ls_dir);
        self.next_guide_ls = None;
        if prev != 0 {
            let btn = if prev > 0 { GamepadButton::DpadUp } else { GamepadButton::DpadDown };
            let _ = self.chords.on_button(btn, false, now_ms);
        }
    }

    fn shown_guide_hold(&self) -> Option<GuideSheetHold> {
        if !self.guide_sheet_shown { return None; }
        self.guide_sheet_owner.as_ref().map(|owner| GuideSheetHold(std::sync::Arc::downgrade(owner)))
    }

    fn hide_guide_sheet(&mut self) {
        self.guide_sheet_deadline = None;
        self.guide_sheet_shown = false;
    }

    fn update_button(&mut self, bit: u16, buttons: u16, misc: bool, swap: bool, now: Instant) -> Option<Press> {
        let pressed = buttons & bit != 0;
        let now_ms = self.chord_now_ms(now);
        if bit == BTN_GUIDE {
            let _ = self.chords.on_button(GamepadButton::Guide, pressed, now_ms);
            if pressed {
                self.guide_sheet_owner = None;
                self.guide_down = true;
                // Only an overlapping X still in the chord window can be consumed.
                let follows_held_x = self.prev_buttons & buttons & BTN_X != 0;
                self.guide_chorded = follows_held_x || self.quick_latched.active();
                self.guide_tap_until = Some(now + CHORD_SHEET_HOLD_DELAY);
                self.guide_sheet_deadline = self.guide_tap_until.filter(|_| !self.guide_chorded);
                self.guide_sheet_shown = false;
                self.guide_b_deadline = None;
                self.guide_b_bit = None;
                self.guide_b_touched = false;
                if follows_held_x && self.pending_west.take().is_some() && !self.quick_latched.active() {
                    return Some(Press::ToggleOsk);
                }

                // An existing X gesture or a fresh established Guide partner
                // (including View/Reader) still owns its original route.
                let other_guide_edges = (buttons & !self.prev_buttons)
                    & (BTN_A | BTN_B | BTN_X | BTN_RB | BTN_BACK);
                let follows_held_lb = self.prev_buttons & buttons & BTN_LB != 0;
                if follows_held_lb && other_guide_edges == 0 && !misc && !self.guide_chorded
                    && self.pending_lb.take().is_some()
                {
                    self.guide_chorded = true;
                    self.hide_guide_sheet();
                    return Some(Press::ToggleMagnifier);
                }
                return None;
            }
            let short = self.guide_tap_until.take().is_some_and(|deadline| now < deadline);
            let emit_guide = self.guide_down && short && !self.guide_chorded
                && !self.guide_b_touched && !self.guide_sheet_shown && !self.quick_latched.active();
            self.guide_down = false;
            self.guide_chorded = false;
            self.hide_guide_sheet();
            self.guide_b_deadline = None;
            self.guide_b_bit = None;
            self.guide_b_touched = false;
            self.guide_ls_release_fence |= std::mem::take(&mut self.guide_ls_owned);
            self.release_guide_ls(now_ms);
            return emit_guide.then_some(Press::Guide);
        }
        if !self.guide_down && (self.quick_latched.active() || misc)
            && bit & self.quick_latched.mask(quick_partner_mask(swap)) != 0 {
            return None;
        }
        if bit == BTN_X && !pressed {
            return self.pending_west.take().map(|_| Press::X);
        }
        if bit == BTN_LB && !pressed && self.pending_lb.take().is_some() {
            return Some(Press::Lb);
        }
        if self.guide_down {
            let mapped = button_press(bit, swap);
            // InputPlumber can encode hardware QuickAccess as Guide+South
            // regardless of the user's swap preference.
            let physical_quick = cfg!(all(target_os = "linux", target_arch = "aarch64")) && bit == BTN_A;
            if physical_quick || mapped == Some(Press::A) || mapped == Some(Press::X) || bit == BTN_RB || bit == BTN_LB || bit == BTN_BACK {
                if let Some(gb) = GamepadButton::from_xinput_bit(bit) {
                    let action = self.chords.on_button(gb, pressed, now_ms);
                    if bit == BTN_LB {
                        if pressed {
                            if self.guide_chorded {
                                return None;
                            }
                            self.guide_chorded = true;
                            self.guide_sheet_deadline = None;
                            self.guide_sheet_shown = false;
                            let _ = action;
                            return Some(Press::ToggleMagnifier);
                        }
                        return None;
                    }
                }
                if pressed {
                    if self.guide_chorded {
                        return None;
                    }
                    self.guide_chorded = true;
                    self.guide_sheet_deadline = None;
                    self.guide_sheet_shown = false;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        self.live_capture_partners |= bit & CAPTURE_PARTNERS;
                    }
                    return Some(if physical_quick || mapped == Some(Press::A) {
                        Press::QuickAccess
                    } else if bit == BTN_RB {
                        Press::Screenshot
                    } else if bit == BTN_BACK {
                        Press::SaveClip
                    } else {
                        Press::ToggleOsk
                    });
                }
                return None;
            }
            // Guide + B sustained hold triggers ForceQuitPrompt via GuideChordRecognizer.
            if mapped == Some(Press::B) {
                let _ = self.chords.on_button(GamepadButton::B, pressed, now_ms);
                if pressed {
                    self.guide_b_touched = true;
                    if !self.guide_chorded {
                        self.guide_b_deadline = Some(now + Duration::from_millis(DEFAULT_FORCE_CLOSE_HOLD_MS));
                        self.guide_b_bit = Some(bit);
                    }
                    self.guide_sheet_deadline = None;
                    self.guide_sheet_shown = false;
                } else if self.guide_b_bit == Some(bit) {
                    self.guide_b_deadline = None;
                    self.guide_b_bit = None;
                }
                return None;
            }
        }
        let pending = match bit {
            BTN_X if pressed => Some(&mut self.pending_west),
            BTN_LB if pressed => Some(&mut self.pending_lb),
            _ => None,
        };
        if let Some(pending) = pending {
            *pending = Some(now + super::quick_access::chord_bridge::GUIDE_CHORD_WINDOW);
            return None;
        }
        pressed.then(|| button_press(bit, swap)).flatten()
    }

    fn flush_standalone_chord_partners(&mut self, now: Instant, out: &mut Vec<Press>) {
        for (pending, press) in [(&mut self.pending_west, Press::X), (&mut self.pending_lb, Press::Lb)] {
            if pending.is_some_and(|deadline| now >= deadline) {
                *pending = None;
                out.push(press);
            }
        }
    }

    fn due_chords(&mut self, now: Instant) -> Vec<Press> {
        let mut out = Vec::new();
        self.flush_standalone_chord_partners(now, &mut out);
        if let Some(deadline) = self.guide_b_deadline
            && now >= deadline
        {
            self.guide_b_deadline = None;
            let bit = self.guide_b_bit.take();
            let now_ms = self.chord_now_ms(now);
            let _ = self.chords.tick(now_ms);
            if self.guide_down && !self.guide_chorded && bit.is_some_and(|bit|
                self.prev_buttons & (BTN_GUIDE | bit) == (BTN_GUIDE | bit))
            {
                self.guide_chorded = true;
                self.guide_sheet_deadline = None;
                self.guide_sheet_shown = false;
                out.push(Press::ForceQuitPrompt);
            }
        }
        if self.guide_down && self.guide_ls_dir != 0 {
            let interval = Duration::from_millis(DEFAULT_REPEAT_INTERVAL_MS);
            match self.next_guide_ls {
                None => {
                    self.next_guide_ls = Some(now + interval);
                }
                Some(at) if now >= at => {
                    self.next_guide_ls = Some(now + interval);
                    self.guide_chorded = true;
                    self.guide_sheet_deadline = None;
                    self.guide_sheet_shown = false;
                    out.push(Press::BrightnessStep(self.guide_ls_dir));
                }
                Some(_) => {}
            }
        }
        if let Some(deadline) = self.guide_sheet_deadline
            && now >= deadline
        {
            self.guide_sheet_deadline = None;
            if self.guide_down && !self.guide_chorded {
                self.guide_sheet_owner = Some(std::sync::Arc::new(()));
                self.guide_sheet_shown = true;
            }
        }
        out
    }

    fn due(&mut self, now: Instant, first: Duration, repeat: Duration) -> impl Iterator<Item = Dir> + '_ {
        [Dir::Up, Dir::Down, Dir::Left, Dir::Right].into_iter().enumerate().filter_map(move |(i, dir)| {
            if !self.dpad[i] && !self.stick[i] {
                self.next[i] = None;
                self.repeat_count[i] = 0;
                return None;
            }
            match self.next[i] {
                None => {
                    self.repeat_count[i] = 0;
                    self.next[i] = Some(now + first);
                }
                Some(at) if now >= at => {
                    let interval = accelerated_repeat(repeat, self.repeat_count[i]);
                    self.repeat_count[i] = self.repeat_count[i].saturating_add(1);
                    self.next[i] = Some(now + interval);
                }
                Some(_) => return None,
            }
            Some(dir)
        })
    }

    fn due_navigation(
        &mut self, now: Instant, first: Duration, repeat: Duration,
    ) -> impl Iterator<Item = (Dir, bool, LibraryDirectionHold)> + '_ {
        for i in 0..4 {
            if self.next[i].is_none() || !self.dpad[i] && !self.stick[i] {
                self.library_repeat_holds[i] = None;
            } else if self.library_repeat_holds[i].as_ref().is_some_and(LibraryDirectionHold::retired) {
                // The original directional control, not the controller or
                // other axis, must go neutral before a new repeat can arm.
                self.suppressed_dirs[i] = true;
                self.dpad[i] = false;
                self.stick[i] = false;
                self.next[i] = None;
                self.repeat_count[i] = 0;
                self.library_repeat_holds[i] = None;
            }
        }
        let scheduled = self.next;
        let mut due = [None; 4];
        for (slot, dir) in due.iter_mut().zip(self.due(now, first, repeat)) {
            *slot = Some(dir);
        }
        due.into_iter().flatten().map(move |dir| {
            let i = match dir { Dir::Up => 0, Dir::Down => 1, Dir::Left => 2, Dir::Right => 3 };
            let repeated = scheduled[i].is_some();
            let hold = self.library_repeat_holds[i].get_or_insert_with(LibraryDirectionHold::default).clone();
            (dir, repeated, hold)
        })
    }

    fn due_scroll(&mut self, now: Instant) -> Option<i8> {
        if self.scroll_dir == 0 {
            self.next_scroll = None;
            return None;
        }
        match self.next_scroll {
            None => {
                self.next_scroll = Some(now + SCROLL_REPEAT);
                Some(self.scroll_dir)
            }
            Some(at) if now >= at => {
                self.next_scroll = Some(now + SCROLL_REPEAT);
                Some(self.scroll_dir)
            }
            Some(_) => None,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.next
            .into_iter()
            .flatten()
            .chain(self.next_scroll)
            .chain(self.pending_lb)
            .chain(self.guide_b_deadline)
            .chain(self.next_guide_ls)
            .chain(self.guide_sheet_deadline)
            .min()
    }
}

#[derive(Default)]
struct PadTouches {
    owner: Option<u32>,
    last: [client::TouchpadFinger; 2],
    blocked: bool,
}

impl PadTouches {
    /// The UI receives ordinary trigger Press edges without device IDs.
    /// Do not lend another controller's current contact to that edge.
    /// Ordinary Shift/Enter/navigation edges still follow their old path.
    fn cancel_foreign_trigger(&mut self, pads: &[client::LauncherPadSample],
        source: u32, ambiguous: bool) -> bool {
        let foreign = self.owner.is_some_and(|id| id != source)
            || pads.iter().any(|pad| pad.id != source
                && pad.touchpads.iter().any(|finger| finger.down || finger.click))
            || (ambiguous && pads.iter().any(|pad|
                pad.touchpads.iter().any(|finger| finger.down || finger.click)));
        if !foreign { return false; }
        self.owner = None;
        self.last = Default::default();
        self.blocked = true;
        true
    }

    fn update(&mut self, pads: &[client::LauncherPadSample]) -> Option<PadEvent> {
        let mut active = pads.iter().filter(|p| p.touchpads.iter().any(|t| t.down || t.click));
        let first = active.next();
        let lost = self.owner.is_some_and(|id| !pads.iter().any(|p| p.id == id));
        let changed = self.owner.zip(first).is_some_and(|(id, p)| id != p.id);
        self.blocked = first.is_some() && (self.blocked || lost || changed || active.next().is_some());
        if self.blocked || lost {
            self.last = Default::default();
            return self.owner.take().map(|_| PadEvent::CancelTouchpads);
        }
        self.owner = first.map(|p| p.id);
        let current = first.map(|p| p.touchpads).unwrap_or_default();
        if self.last == current {
            return None;
        }
        self.last = current;
        Some(PadEvent::Touchpads(current))
    }
}

// Track only the hold that produced a genuine standalone X through the
// existing chord logic. Raw levels may revoke it, never create a shortcut.
#[derive(Default)]
struct OskXHold {
    owner: Option<u32>,
}

impl OskXHold {
    fn sole_unmodified_x(pads: &[client::LauncherPadSample]) -> Option<u32> {
        let mut west = pads.iter().filter(|pad| pad.buttons & BTN_X != 0);
        let first = west.next()?;
        (first.buttons & BTN_GUIDE == 0 && west.next().is_none()).then_some(first.id)
    }

    fn cancel(&mut self) -> bool {
        self.owner.take().is_some()
    }

    fn cancel_if_lost(&mut self, current: Option<u32>) -> bool {
        self.owner != current && self.cancel()
    }

    fn envelope(&mut self, press: Press, source: Option<u32>, current: Option<u32>) -> PadEvent {
        if press == Press::X && source.is_some() && source == current && self.owner.is_none() {
            self.owner = source;
            PadEvent::OskHeldXPress
        } else {
            PadEvent::Press(press)
        }
    }
}

// A tap must start and end on one physical button. Never transfer a
// pending confirmation to another pad, even when the count is unchanged.
#[derive(Default)]
struct ConfirmHold {
    owner: Option<(u32, u16, Instant)>,
    wait_neutral: bool,
}

impl ConfirmHold {
    fn update(
        &mut self,
        pads: &[client::LauncherPadSample],
        bit: u16,
        presses: &mut Vec<Press>,
        now: Instant,
    ) -> Option<PadEvent> {
        let mut down = pads.iter().filter(|p| p.buttons & bit != 0);
        let first = down.next();
        let single = first.filter(|p| p.buttons & BTN_GUIDE == 0 && !p.misc && down.next().is_none());
        if let Some((id, original, start)) = self.owner {
            presses.retain(|p| *p != Press::A);
            if bit == original && single.is_some_and(|p| p.id == id) {
                return None;
            }
            self.owner = None;
            self.wait_neutral = first.is_some();
            let released = original == bit && first.is_none()
                && pads.iter().any(|p| p.id == id && p.buttons & BTN_GUIDE == 0 && !p.misc);
            return Some(PadEvent::ConfirmDown(false, released.then_some(start), now));
        }
        // Require a fresh, non-chorded edge. Releasing Guide first or
        // leaving the second pad held after a collision is not a new A.
        if !self.wait_neutral && let Some(pad) = single && presses.contains(&Press::A) {
            self.owner = Some((pad.id, bit, now));
            return Some(PadEvent::ConfirmDown(true, Some(now), now));
        }
        self.wait_neutral = first.is_some();
        presses.retain(|p| *p != Press::A);
        None
    }
}

fn next_repeat(held: &HashMap<u32, HeldDirections>, now: Instant) -> Option<Duration> {
    held.values().filter_map(HeldDirections::next_deadline).min().map(|at| at.saturating_duration_since(now))
}

// This cache is cosmetic: the existing stamped focus/input queue remains
// the only delivery path for actions, holds and chords.
static ACTIVE_PAD_GLYPH: AtomicU8 = AtomicU8::new(0);

fn active_glyph_code(hint: Option<client::pads::LauncherGlyphFamily>) -> u8 {
    use client::pads::LauncherGlyphFamily::*;
    match hint {
        Some(Xbox) => 1,
        Some(PlayStation) => 2,
        Some(Nintendo) => 3,
        Some(SteamDeck) => 4,
        None => 0,
    }
}

fn glyph_family_for_code(code: u8) -> Option<super::paint::GlyphFamily> {
    use super::paint::GlyphFamily::*;
    match code {
        1 => Some(Xbox),
        2 => Some(PlayStation),
        3 => Some(Nintendo),
        4 => Some(SteamDeck),
        _ => None,
    }
}

pub(super) fn active_pad_glyph_family() -> Option<super::paint::GlyphFamily> {
    glyph_family_for_code(ACTIVE_PAD_GLYPH.load(Ordering::Relaxed))
}

fn guide_glyph_key() -> egui::Id { egui::Id::unique("root-held-guide-physical-glyph") }
pub(super) fn held_guide_family(ctx: &egui::Context) -> Option<super::paint::GlyphFamily> {
    ctx.data(|data| data.get_temp::<u8>(guide_glyph_key())).and_then(glyph_family_for_code)
}
fn publish_guide_family(ctx: &egui::Context, code: u8) {
    let changed = ctx.data_mut(|data| {
        let key = guide_glyph_key();
        if data.get_temp::<u8>(key).unwrap_or(0) == code { return false; }
        if code == 0 { data.remove::<u8>(key); } else { data.insert_temp(key, code); }
        true
    });
    if changed { ctx.request_repaint_of(egui::ViewportId::ROOT); }
}
fn sheet_source_glyph(
    mut owners: impl Iterator<Item=u32>, frame: &client::LauncherPadFrame,
) -> Option<client::pads::LauncherGlyphFamily> {
    let id = owners.next()?;
    if owners.next().is_some() || frame.connected != frame.pads.len() { return None; }
    let mut same = frame.pads.iter().filter(|p| p.id == id);
    let p = same.next()?;
    if same.next().is_some() || p.buttons & BTN_GUIDE == 0 { return None; }
    p.glyph_family
}

#[test]
fn m22_sheet_source_is_held_pad_not_latest_other_controller_or_hotplug() {
    use client::pads::LauncherGlyphFamily::{Nintendo, PlayStation};
    let mut frame = client::LauncherPadFrame::default();
    frame.connected = 2;
    frame.pads = vec![
        client::LauncherPadSample { id: 11, glyph_family: Some(Nintendo), buttons: BTN_GUIDE, ..Default::default() },
        client::LauncherPadSample { id: 22, glyph_family: Some(PlayStation), buttons: BTN_X, ..Default::default() },
    ];
    assert_eq!(sheet_source_glyph([11].into_iter(), &frame), Some(Nintendo));
    assert_eq!(sheet_source_glyph([22].into_iter(), &frame), None);
    frame.pads[1].buttons = BTN_GUIDE;
    assert_eq!(sheet_source_glyph([11,22].into_iter(), &frame), None);
    frame.pads.remove(0);
    assert_eq!(sheet_source_glyph([11].into_iter(), &frame), None);
    assert_eq!(sheet_source_glyph([22].into_iter(), &frame), None);
    frame.connected = 1;
    assert_eq!(sheet_source_glyph([22].into_iter(), &frame), Some(PlayStation));
}

fn observed_glyph(
    owner: &mut Option<u32>, source: Option<u32>, pads: &[client::LauncherPadSample],
) -> Option<client::pads::LauncherGlyphFamily> {
    if let Some(id) = source { *owner = Some(id); }
    let live = pads.iter().find(|pad| Some(pad.id) == *owner);
    if live.is_none() { *owner = None; }
    live.and_then(|pad| pad.glyph_family)
}

#[cfg(test)]
#[test]
fn launcher_chrome_glyph_is_bound_to_the_acting_connected_pad() {
    use client::pads::LauncherGlyphFamily::*;
    let pads = [Xbox, PlayStation, SteamDeck, Nintendo].into_iter().enumerate().map(|(i, family)|
        client::LauncherPadSample { id: i as u32 + 1, glyph_family: Some(family), ..Default::default() }
    ).collect::<Vec<_>>();
    let mut owner = None;
    assert_eq!(observed_glyph(&mut owner, None, &pads), None);
    for pad in &pads {
        assert_eq!(observed_glyph(&mut owner, Some(pad.id), &pads), pad.glyph_family);
        assert_eq!(observed_glyph(&mut owner, None, &pads), pad.glyph_family);
    }
    assert_eq!(observed_glyph(&mut owner, None, &pads[..3]), None);
    assert_eq!(owner, None);
}

// Keep a single producer's untouched physical inventory, including all
// overlapping buttons, until the exact chord source actually comes neutral.
#[derive(Default)]
struct ForceQuitProof {
    generation: u64,
    active: Option<(ForceQuitTicket, usize, Vec<u32>, bool)>,
}

fn force_quit_inventory(frame: &client::LauncherPadFrame) -> Vec<u32> {
    let mut ids: Vec<_> = frame.pads.iter().map(|p| p.id).collect();
    ids.sort_unstable();
    ids
}

fn force_quit_neutral(frame: &client::LauncherPadFrame) -> bool {
    !frame.pads.is_empty() && frame.pads.iter().all(|p| {
        p.buttons == 0 && !p.misc
            && [p.lx, p.ly, p.rx, p.ry].iter().all(|v| v.abs() <= 0.20)
            && p.lt <= TRIGGER_RELEASE_THRESHOLD && p.rt <= TRIGGER_RELEASE_THRESHOLD
            && p.touchpads.iter().all(|t| !t.down && !t.click)
    })
}

impl ForceQuitProof {
    fn revoke(&mut self) -> Option<ForceQuitEvent> {
        self.active.take().map(|(ticket, _, _, _)| ForceQuitEvent::Revoked(ticket))
    }

    fn begin(&mut self, source: u32, swap: bool, frame: &client::LauncherPadFrame) -> Option<ForceQuitEvent> {
        let mask = BTN_GUIDE | if swap { BTN_A } else { BTN_B };
        if self.active.is_some() || !frame.pads.iter().any(|p| p.id == source && p.buttons & mask == mask) {
            return None;
        }
        self.generation = self.generation.wrapping_add(1).max(1);
        let ticket = ForceQuitTicket { source, generation: self.generation };
        self.active = Some((ticket, frame.connected, force_quit_inventory(frame), false));
        Some(ForceQuitEvent::Prompt(ticket))
    }

    fn observe(&mut self, frame: &client::LauncherPadFrame, active: bool) -> Option<ForceQuitEvent> {
        let (ticket, count, inventory, neutral) = self.active.as_ref()?;
        let ticket = *ticket;
        if !active || *count != frame.connected || *inventory != force_quit_inventory(frame)
            || !frame.pads.iter().any(|p| p.id == ticket.source)
            || (*neutral && frame.pads.iter().any(|p| p.buttons & BTN_GUIDE != 0))
        {
            return self.revoke();
        }
        if !*neutral && force_quit_neutral(frame) {
            if let Some((_, _, _, neutral)) = &mut self.active { *neutral = true; }
            return Some(ForceQuitEvent::Neutral(ticket));
        }
        None
    }
}

fn read_pads(frames: mpsc::Receiver<SampleFrame>, tx: mpsc::Sender<PadEvent>, ctx: egui::Context) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let _voice_lifetime=pad_voice::ReaderGuard;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let route = ctx.data(|d| d.get_temp::<SharedRoute>(egui::Id::NULL));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let input = ctx.data(|d| d.get_temp::<Input>(egui::Id::NULL));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut stamp = InputStamp::default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let output = Input::output_gate(&ctx);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut wake_samples = Input::sample_track();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut output_was_ready = true;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let focus = ctx.data(|d| d.get_temp::<PadFocus>(egui::Id::NULL)).unwrap_or_default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut seen_focus = 0;
    let mut held = HashMap::<u32, HeldDirections>::new();
    let fps_pad_input = qam_fps_pad_input(&ctx);
    let quicktest_release = quicktest_release(&ctx);
    let mut fps_pad_generation = 0;
    let mut connected: Option<usize> = None;
    let mut glyph_owner = None;
    let mut touches = PadTouches::default();
    let mut confirm = ConfirmHold::default();
    let mut osk_x_hold = OskXHold::default();
    let mut revoked_confirm = false;
    let mut revoked_touches = false;
    let mut revoked_osk_x = false;
    let mut sheet_sent = false;
    let mut sheet_owner = None;
    let mut presses = Vec::new();
    let mut force_quit = ForceQuitProof::default();
    let mut force_quit_raw = client::LauncherPadFrame::default();
    let mut reader_view=ReaderViewChord::default();
    let mut capture_inventory = CaptureInventory::default();
    let capture_mark = ctx.data(|d| d.get_temp::<CapturePadMark>(capture_pad_key()));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut fallback_fences = HashMap::new();
    #[allow(unused_mut)]
    let mut revoked_force_quit = None;
    'reader: loop {
        // Block until a sample arrives or an actual repeat is due.
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let queued = {
            let before=pad_voice::observing().then(client::voice::ptt::pad_generation);
            match frames.try_recv() {
                Ok(f)=>Some(Ok(f)), Err(mpsc::TryRecvError::Empty)=>{if let Some(epoch)=before {pad_voice::drained(epoch);} None},
                Err(mpsc::TryRecvError::Disconnected)=>Some(Err(mpsc::RecvTimeoutError::Disconnected)),
            }
        };
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let queued=None;
        let frame = queued.unwrap_or_else(||match next_repeat(&held, Instant::now()) {
            Some(wait) => frames.recv_timeout(wait),
            None => frames.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let frame = if let Some(input) = &input {
            let current = input.stamp();
            let ready = input.accepts(current) && output.as_ref().is_none_or(|gate| gate.permits(current));
            let changed = current != stamp;
            let keep = !changed || wake_samples.transition(current);
            if changed || (output_was_ready && !ready) {
                paint_qam_fps_pad(&ctx, None);
                pad_voice::arm(None);
                revoked_force_quit = force_quit.revoke().or(revoked_force_quit);
                force_quit_raw = client::LauncherPadFrame::default();
                reader_view.retire();
                stamp = current;
                if keep {
                    for pad in held.values_mut() {
                        pad.rebaseline(pad.last_raw);
                    }
                } else {
                    held.clear();
                }
                presses.clear();
                connected = None;
                revoked_touches |= touches.owner.is_some();
                touches = PadTouches::default();
                revoked_confirm |= confirm.owner.is_some();
                confirm = ConfirmHold::default();
                revoked_osk_x |= osk_x_hold.cancel();
                publish_guide_family(&ctx, 0);
                // Keep the last published visibility until the normal sender
                // can publish the first valid false for this new input epoch.
            }
            output_was_ready = ready;
            // SDL sends changes only. A sample taken while the output fence
            // was closed may establish physical levels, never an edge. Do
            // not let a late prior generation overwrite an observed current
            // pad, including a same-number replacement after rapid wakes.
            if let Ok((published, raw)) = &frame {
                match wake_samples.observe(*published, ready) {
                    Some(true) => {}
                    Some(false) => {
                        reader_view.retire();
                        let mut previous = std::mem::take(&mut held);
                        held.extend(raw.pads.iter().map(|p| {
                            let mut state = previous.remove(&p.id).unwrap_or_default();
                            state.rebaseline(*p);
                            (p.id, state)
                        }));
                        publish_guide_family(&ctx, 0);
                        continue;
                    }
                    None => continue,
                }
            } else if !ready && matches!(&frame, Err(mpsc::RecvTimeoutError::Timeout)) {
                continue;
            }
            frame.map(|(_, raw)| raw)
        } else {
            frame.map(|(_, raw)| raw)
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let active = {
            let current = focus.stamp();
            if current != seen_focus {
                paint_qam_fps_pad(&ctx, None);
                revoked_force_quit = force_quit.revoke().or(revoked_force_quit);
                force_quit_raw = client::LauncherPadFrame::default();
                reader_view.retire();
                seen_focus = current;
                for state in held.values_mut() {
                    state.rebaseline(state.last_raw);
                }
                revoked_confirm |= confirm.owner.is_some();
                confirm = ConfirmHold::default();
                revoked_osk_x |= osk_x_hold.cancel();
                revoked_touches |= touches.owner.is_some();
                touches = PadTouches::default();
            }
            current & 1 == 0
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let active = true;
        // Snapshot before translating any physical edges. A newer ROOT
        // retirement can overtake this entire batch; the old epoch stays on
        // its events and is rejected at the real drain.
        let quicktest_batch = quicktest_release.as_ref().map(|release| release.lock().begin_batch_with_fallback());
        if let Some((_, pending, fallback)) = &quicktest_batch {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let mut retired = {
                rebaseline_quicktest_sources(&mut held, pending, frame.as_ref().ok());
                rebaseline_quicktest_fallbacks(&mut held, &mut fallback_fences, fallback,
                    client::pads::fallback_quicktest_current)
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let mut retired = {
                let _ = fallback;
                std::collections::BTreeSet::new()
            };
            retired.extend(pending.iter().copied());
            if !retired.is_empty() {
                reader_view.retire();
                if confirm.owner.is_some_and(|(id, _, _)| retired.contains(&id)) {
                    revoked_confirm = true;
                    confirm = ConfirmHold::default();
                }
                if touches.owner.is_some_and(|id| retired.contains(&id)) {
                    revoked_touches = true;
                    touches = PadTouches {
                        blocked: !cfg!(all(target_os = "linux", target_arch = "aarch64")),
                        ..Default::default()
                    };
                }
                if osk_x_hold.owner.is_some_and(|id| retired.contains(&id)) {
                    revoked_osk_x |= osk_x_hold.cancel();
                }
                if force_quit.active.as_ref().is_some_and(|(ticket, _, _, _)| retired.contains(&ticket.source)) {
                    revoked_force_quit = force_quit.revoke().or(revoked_force_quit);
                }
            }
        }
        let send_event = |e: PadEvent, fps_tick: Option<QamFpsPadTick>,
                          movement: Option<(u32, bool, LibraryDirectionHold)>| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let e = match e {
                PadEvent::Press(Press::SaveClip) => {
                    let Some(queued) = super::capture_replay_queue_stamp() else { return true; };
                    PadEvent::Replay(queued)
                }
                PadEvent::Press(Press::Screenshot) =>
                    PadEvent::Screenshot(crate::overlay::shot_route::capture_pad_stamp()),
                other => other,
            };
            let is_press = matches!(e, PadEvent::Press(_) | PadEvent::ReaderViewChord(_) | PadEvent::OskHeldXPress | PadEvent::ForceQuitWitness(ForceQuitEvent::Prompt(_)));
            let deliver = |tx: &mpsc::Sender<PadEvent>, e: PadEvent| {
                let e = if let (PadEvent::Press(Press::Move(dir)), Some((source, repeated, hold))) = (&e, movement) {
                    // A later edge may arrive before ROOT consumes this one.
                    // Carry the exact event's evidence through the channel.
                    let fps = fps_pad_input.as_ref()
                        .filter(|_| matches!(dir, Dir::Left | Dir::Right))
                        .map(|input| input.lock().packet(fps_tick));
                    PadEvent::NavigationMove { dir: *dir, source, repeated, fps, hold: Some(hold) }
                } else { e };
                let e = stamp_capture_pad(&ctx, e);
                let e = if let Some((epoch, _, _)) = &quicktest_batch
                    && !matches!(e, PadEvent::Connected(_))
                {
                    PadEvent::QuickTestStamped(*epoch, Box::new(e))
                } else { e };
                tx.send(e).is_ok()
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let is_press = is_press || matches!(e, PadEvent::Replay(_) | PadEvent::Screenshot(_));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !matches!(e, PadEvent::Connected(_)) && focus.stamp() != seen_focus {
                return true;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let ok = if let Some(input) = &input {
                // Same lock order as invalidate_input: route, then watch.
                let mut route = route.as_ref().map(|r| r.lock().unwrap_or_else(|e| e.into_inner()));
                let Some(sent) = input.if_current(stamp, || {
                    if output.as_ref().is_some_and(|gate| !gate.permits(stamp)) {
                        return true;
                    }
                    if let Some(route) = &mut route {
                        route.rotate(stamp);
                        deliver(&route.tx, e)
                    } else {
                        deliver(&tx, e)
                    }
                }) else { return true };
                sent
            } else {
                deliver(&tx, e)
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let ok = deliver(&tx, e);
            if ok {
                if active && is_press {
                    crate::perf_trace::mark_input();
                }
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
            ok
        };
        let send = |e| send_event(e, None, None);
        if std::mem::take(&mut revoked_confirm) && !send(PadEvent::ConfirmDown(false, None, Instant::now())) { return; }
        if std::mem::take(&mut revoked_touches) && !send(PadEvent::CancelTouchpads) { return; }
        if std::mem::take(&mut revoked_osk_x) && !send(PadEvent::CancelOskXHold) { return; }
        if let Some(revoked) = revoked_force_quit.take() {
            if !send(PadEvent::ForceQuitWitness(revoked)) { return; }
        }
        match frame {
            Ok(mut frame) => {
                // Drain to the latest frame, processing button edges in order.
                loop {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let initial = connected.is_none() && stamp == InputStamp::default();
                    if let Some(mark) = &capture_mark {
                        let before = mark.load(Ordering::Acquire);
                        capture_inventory.observe(&frame, mark);
                        if before != mark.load(Ordering::Acquire) && menu_chords::draft(&ctx).is_some() {
                            ctx.request_repaint_of(egui::ViewportId::ROOT);
                        }
                    }
                    // A replacement can leave the count unchanged, or a
                    // disconnect and reconnect can queue before a single draw.
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if connected.is_some()
                        && (connected != Some(frame.connected) || frame.pads.iter().any(|pad| !held.contains_key(&pad.id)))
                    {
                        let pending = focus.0.inventory_changed.swap(true, Ordering::AcqRel);
                        // Count changes already repaint through Connected.
                        if !pending && active && connected == Some(frame.connected) {
                            ctx.request_repaint_of(egui::ViewportId::ROOT);
                        }
                    }
                    if connected != Some(frame.connected) {
                        connected = Some(frame.connected);
                        if !send(PadEvent::Connected(frame.connected)) {
                            return;
                        }
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        retire_queued_fallback_frames(&mut fallback_fences, &mut frame,
                            client::pads::fallback_quicktest_current);
                        // The native fallback can reuse a numeric launcher id.
                        // A different sampled incarnation has no old holds/chord receipt.
                        for sample in &frame.pads {
                            if let Some(stamp) = sample.fallback_quicktest
                                && let Some(state) = held.get_mut(&sample.id)
                                && state.last_raw.fallback_quicktest.is_none_or(|old| !old.same_source(stamp))
                            {
                                *state = HeldDirections::baseline(*sample);
                                if confirm.owner.is_some_and(|(id, _, _)| id == sample.id) {
                                    confirm = ConfirmHold::default();
                                    if !send(PadEvent::ConfirmDown(false, None, Instant::now())) { return; }
                                }
                                if touches.owner == Some(sample.id) {
                                    touches = PadTouches::default();
                                    if !send(PadEvent::CancelTouchpads) { return; }
                                }
                                if osk_x_hold.owner == Some(sample.id) && osk_x_hold.cancel()
                                    && !send(PadEvent::CancelOskXHold) { return; }
                                if force_quit.active.as_ref().is_some_and(|(ticket, _, _, _)| ticket.source == sample.id)
                                    && let Some(revoked) = force_quit.revoke()
                                    && !send(PadEvent::ForceQuitWitness(revoked)) { return; }
                            }
                        }
                    }
                    // Observe untouched physical levels before navigation masks/remaps.
                    force_quit_raw = frame.clone();
                    let reader_allowed=active&&!quicktest_boundary_frame(&ctx)
                        &&quicktest_batch.as_ref().is_none_or(|(_,pending,fallback)|pending.is_empty()&&fallback.is_empty());
                    let reader_offer=reader_view_offer(&ctx);
                    let reader_claim=reader_view.observe(&force_quit_raw,reader_offer,reader_allowed);
                    let mut reader_ticket=None;
                    let x_current = active.then(|| OskXHold::sole_unmodified_x(&force_quit_raw.pads)).flatten();
                    if osk_x_hold.cancel_if_lost(x_current) && !send(PadEvent::CancelOskXHold) { return; }
                    if let Some(witness) = force_quit.observe(&force_quit_raw, active) {
                        if !send(PadEvent::ForceQuitWitness(witness)) { return; }
                    }
                    #[cfg(all(target_os="linux",target_arch="aarch64"))]
                    pad_voice::sample(&mut frame,active && focus.stamp()==seen_focus);
                    // A lost or replaced source can't lend its old receipt.
                    let same_fps_inventory = held.len() == frame.pads.len()
                        && frame.pads.iter().all(|sample| held.contains_key(&sample.id));
                    // Drop disconnected pads.
                    held.retain(|id, _| frame.pads.iter().any(|p| p.id == *id));
                    presses.clear();
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let mut navigation = Navigation::default();
                    let mut glyph_source = None;
                    let mut multiple_glyph_sources = false;
                    let mut x_source = None;
                    let mut x_presses = 0;
                    let mut sheet_zoom = SheetZoomEdges::default();
                    let mut trigger_source = None;
                    let mut trigger_sources_ambiguous = false;
                    let fps_inventory_unchanged = same_fps_inventory;
                    if !fps_inventory_unchanged { paint_qam_fps_pad(&ctx, None); }
                    let fps_scope = fps_pad_input.as_ref().and_then(|input| input.lock().scope);
                    for sample in &mut frame.pads {
                        let before = presses.len();
                        let known_pad = held.contains_key(&sample.id);
                        let raw_sample = force_quit_raw.pads.iter().find(|raw| raw.id == sample.id)
                            .copied().unwrap_or(*sample);
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let state = held.entry(sample.id).or_default();
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let state = held.entry(sample.id).or_insert_with(|| {
                            // An empty inventory breaks continuity, including
                            // when SDL reuses an id. Only a newly attached
                            // pad needs to establish its first raw baseline.
                            if initial && sample.fallback_quicktest.is_none() && !quicktest_batch.as_ref().is_some_and(|(_, pending, _)|
                                pending.contains(&sample.id))
                            {
                                HeldDirections::default()
                            } else {
                                HeldDirections::baseline(*sample)
                            }
                        });
                        let sheet_before = state.shown_guide_hold();
                        let guide_was_down = state.guide_down;
                        let lb_was_pending = state.pending_lb.is_some();
                        state.fps_raw.observe(&raw_sample, &mut fps_pad_generation, active && known_pad && raw_sample.buttons & BTN_GUIDE == 0, fps_scope);
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        state.suppress_held(sample);
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        navigation.update(state, sample, &mut presses);
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        state.update_sample(sample, &mut presses);
                        sheet_zoom.observe(sheet_before, &presses[before..]);
                        if let Some(claim)=ReaderViewClaim::for_sample(reader_claim,&raw_sample,
                            reader_allowed&&reader_offer.is_some()) {
                            // Only this exact source's existing Guide+View chord
                            // is reserved. A failed reader receipt never becomes
                            // a clip, but every non-reader game chord is untouched.
                            reader_ticket=claim.take_save_clip(sample.id,before,&mut presses);
                        }
                        if active {
                            if presses[before..].iter().any(|press| matches!(press, Press::Lt | Press::Rt)) {
                                trigger_sources_ambiguous |= trigger_source.is_some_and(|id| id != sample.id);
                                trigger_source = Some(sample.id);
                            }
                            let emitted = presses[before..].iter().filter(|&&press| press == Press::X).count();
                            if emitted != 0 {
                                x_source = Some(sample.id);
                                x_presses += emitted;
                            }
                        }
                        // Identify the pad at the physical edge, including
                        // Guide or LB when its action is deliberately deferred.
                        let fresh_guide = !guide_was_down && state.guide_down;
                        let fresh_lb = !lb_was_pending && state.pending_lb.is_some();
                        if active && (presses.len() != before || fresh_guide || fresh_lb) {
                            multiple_glyph_sources |= glyph_source.replace(sample.id).is_some();
                        }
                        if !active {
                            // Keep Guide edges/chords for background wake, but
                            // never arm a direction or chord timer in a hidden window.
                            state.pending_west = None;
                            state.pending_lb = None;
                            state.dpad = [false; 4];
                            state.stick = [false; 4];
                            state.next = [None; 4];
                            state.repeat_count = [0; 4];
                            state.scroll_dir = 0;
                            state.next_scroll = None;
                            state.guide_b_deadline = None;
                            state.guide_b_bit = None;
                            state.guide_ls_release_fence |= std::mem::take(&mut state.guide_ls_owned);
                            let now_ms = state.chord_now_ms(Instant::now());
                            state.release_guide_ls(now_ms);
                            state.hide_guide_sheet();
                        }
                    }
                    // Multiple acting pads in one sample do not independently
                    // establish whose physical button labels are on screen.
                    if multiple_glyph_sources { glyph_owner = None; }
                    let observed = observed_glyph(&mut glyph_owner,
                        glyph_source.filter(|_| !multiple_glyph_sources), &frame.pads);
                    let glyph = active_glyph_code(observed);
                    if !cfg!(test) && ACTIVE_PAD_GLYPH.swap(glyph, Ordering::Relaxed) != glyph && active {
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                    }
                    if !active {
                        for p in presses.drain(..).filter(|p| is_background_hotkey(*p)) {
                            if !send(PadEvent::Press(p)) {
                                return;
                            }
                            // Pump the background event loop, never raise or focus ROOT.
                            ctx.send_viewport_cmd_to(
                                egui::ViewportId::ROOT,
                                egui::ViewportCommand::RequestPaintWhileHidden,
                            );
                            crate::ingame::wake(&ctx, Duration::ZERO);
                        }
                        break;
                    }
                    let bit = if swapped_ab() { BTN_B } else { BTN_A };
                    let transition = confirm.update(&frame.pads, bit, &mut presses, Instant::now());
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    navigation.resolve(&mut held, &presses);
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    if presses.iter().copied().any(is_repeat_boundary) {
                        for pad in held.values_mut() {
                            pad.cancel_repeats();
                        }
                    }
                    let witnessed_x = x_source.filter(|_| x_presses == 1);
                    if let Some(source) = trigger_source
                        && touches.cancel_foreign_trigger(&frame.pads, source, trigger_sources_ambiguous)
                        && !send(PadEvent::CancelTouchpads)
                    {
                        return;
                    }
                    if presses.is_empty()&&let Some(ticket)=reader_ticket
                        && !send(PadEvent::ReaderViewChord(ticket)){return;}
                    for p in presses.drain(..) {
                        if sheet_sent && p == Press::ToggleMagnifier {
                            // An anonymous or competing short chord cannot escape the
                            // sheet as an ordinary press, even if close is in this drain.
                            if let Some(e) = sheet_zoom.event(sheet_owner.as_ref()) && !send(e) { return; }
                            continue;
                        }
                        if !send(osk_x_hold.envelope(p, witnessed_x, x_current)) {
                            return;
                        }
                    }
                    if let Some(event) = touches.update(&frame.pads) && !send(event) {
                        return;
                    }
                    if let Some(event) = transition && !send(event) {
                        return;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if input.is_some() {
                        // Check each published stamp before draining further frames.
                        break;
                    }
                    if !held.is_empty() {
                        // Finish the direction edge before draining its release.
                        break;
                    }
                    let next = frames.try_recv();
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let next = next.map(|(_, raw)| raw);
                    match next {
                        Ok(next) => frame = next,
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => continue 'reader,
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(mark) = &capture_mark { capture_inventory.observe(&LauncherPadFrame::default(), mark); }
                #[cfg(all(target_os="linux",target_arch="aarch64"))]
                pad_voice::arm(None);
                paint_qam_fps_pad(&ctx, None);
                // End of the producer is a cancellation, never a release.
                if let Some(witness) = force_quit.revoke() { send(PadEvent::ForceQuitWitness(witness)); }
                if !cfg!(test) { ACTIVE_PAD_GLYPH.store(0, Ordering::Relaxed); }
                publish_guide_family(&ctx, 0);
                if sheet_sent {
                    send(PadEvent::GuideChordSheet(false, None));
                }
                if confirm.owner.is_some() {
                    send(PadEvent::ConfirmDown(false, None, Instant::now()));
                }
                if osk_x_hold.cancel() {
                    send(PadEvent::CancelOskXHold);
                }
                if touches.owner.is_some() {
                    send(PadEvent::CancelTouchpads);
                }
                if connected.is_some_and(|n| n > 0) {
                    send(PadEvent::Connected(0));
                }
                return;
            }
        }
        let (first, repeat) = repeat_times(REPEAT_LEVEL.load(Ordering::Relaxed));
        let now = Instant::now();
        let mut quit_sources = Vec::new();
        let x_current = OskXHold::sole_unmodified_x(&force_quit_raw.pads);
        let exclusive_fps_source = (held.values().filter(|pad| pad.fps_raw.down.iter().any(|&down| down)).count() == 1)
            && active;
        for (&source, state) in held.iter_mut() {
            let physical_tick = state.fps_raw.tick;
            if let Some(tick) = &mut state.fps_raw.tick { tick.fresh = false; }
            for (dir, repeated, hold) in state.due_navigation(now, first, repeat) {
                let fps_tick = physical_tick.filter(|tick| exclusive_fps_source && tick.hold.dir == dir);
                if !send_event(PadEvent::Press(Press::Move(dir)), fps_tick, Some((source, repeated, hold))) {
                    return;
                }
            }
            if let Some(scroll) = state.due_scroll(now) {
                if !send(PadEvent::Press(Press::Scroll(scroll))) {
                    return;
                }
            }
            if active {
                for chord in state.due_chords(now) {
                    if chord == Press::ForceQuitPrompt {
                        quit_sources.push(source);
                    } else if !send(osk_x_hold.envelope(chord, Some(source), x_current)) {
                        return;
                    }
                }
            }
        }
        if !quit_sources.is_empty() {
            if let Some(witness) = force_quit.revoke() {
                if !send(PadEvent::ForceQuitWitness(witness)) { return; }
            }
            if quit_sources.len() == 1
                && let Some(witness) = force_quit.begin(quit_sources[0], swapped_ab(), &force_quit_raw)
                && !send(PadEvent::ForceQuitWitness(witness))
            {
                return;
            }
        }
        let any_shown = active && held.values().any(|s| s.guide_sheet_shown);
        if any_shown || sheet_sent {
            let source = if any_shown { sheet_source_glyph(
                held.iter().filter_map(|(&id, state)| state.guide_sheet_shown.then_some(id)), &force_quit_raw,
            ) } else { None };
            publish_guide_family(&ctx, active_glyph_code(source));
        }
        let owner = if any_shown {
            let mut shown = held.values().filter_map(HeldDirections::shown_guide_hold);
            let first = shown.next();
            first.filter(|_| shown.next().is_none())
        } else { None };
        if any_shown != sheet_sent || owner != sheet_owner {
            sheet_sent = any_shown;
            sheet_owner = owner.clone();
            if !send(PadEvent::GuideChordSheet(any_shown, owner)) {
                return;
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w52_quicktest_epoch_rejects_retired_delayed_actions_and_keeps_fresh_batch() {
    let ctx = egui::Context::default();
    let gate = QuickTestRelease::default();
    ctx.data_mut(|d| d.insert_temp(quicktest_release_key(), gate.clone()));
    let (old, pending) = gate.lock().begin_batch();
    assert!(pending.is_empty());
    let envelope = |epoch, press| PadEvent::QuickTestStamped(epoch, Box::new(PadEvent::Press(press)));
    assert!(matches!(quicktest_current_event(&ctx, envelope(old, Press::B)), Some(PadEvent::Press(Press::B))));
    gate.lock().retire(Some(11));
    // Both a just-drained old edge and a late producer deadline are fenced.
    for press in [Press::B, Press::A, Press::Move(Dir::Down), Press::Scroll(1)] {
        assert!(quicktest_current_event(&ctx, envelope(old, press)).is_none());
    }
    assert!(matches!(quicktest_current_event(&ctx, PadEvent::Connected(2)), Some(PadEvent::Connected(2))));
    let (next, sources) = gate.lock().begin_batch();
    assert_ne!(old, next);
    assert_eq!(sources, [11].into_iter().collect::<std::collections::BTreeSet<_>>());
    assert!(matches!(quicktest_current_event(&ctx, envelope(next, Press::Move(Dir::Right))),
        Some(PadEvent::Press(Press::Move(Dir::Right)))));
    assert!(quicktest_current_event(&ctx, PadEvent::QuickTestStamped(next,
        Box::new(envelope(next, Press::A)))).is_none());
    gate.lock().retire(Some(11));
    gate.lock().retire(Some(11));
    gate.lock().retire(Some(0));
    let (newer, sources) = gate.lock().begin_batch();
    assert_ne!(next, newer);
    assert_eq!(sources, [11].into_iter().collect::<std::collections::BTreeSet<_>>());
    assert!(gate.lock().begin_batch().1.is_empty());
}

#[cfg(test)]
#[test]
fn m29h_focus_loss_sleep_and_quicktest_emit_confirm_and_touch_cancel() {
    let confirm_bit = if swapped_ab() { BTN_B } else { BTN_A };
    let finger = client::TouchpadFinger { down: true, click: true, x: 0.5, y: 0.5 };
    let make_pad = |id, buttons, touch| {
        let mut pad = client::LauncherPadSample { id, buttons, ..Default::default() };
        if touch { pad.touchpads[0] = finger; }
        pad
    };
    let make_frame = |pad| LauncherPadFrame { connected: 1, pads: vec![pad] };

    // 1. QuickTest source retirement cancels held confirm & touchpad on the
    // new epoch without re-arming while the retired source stays held.
    {
        let ctx = egui::Context::default();
        let gate = QuickTestRelease::default();
        ctx.data_mut(|d| d.insert_temp(quicktest_release_key(), gate.clone()));
        let (send, frames) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let wrap = |frame: LauncherPadFrame| -> SampleFrame {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { (InputStamp::default(), frame) }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            { frame }
        };
        let reader_ctx = ctx.clone();
        let reader = std::thread::spawn(move || read_pads(frames, tx, reader_ctx));
        send.send(wrap(make_frame(make_pad(11, 0, false)))).unwrap();
        send.send(wrap(make_frame(make_pad(11, confirm_bit, true)))).unwrap();
        let (mut saw_confirm, mut saw_touch) = (false, false);
        while !(saw_confirm && saw_touch) {
            let ev = rx.recv_timeout(Duration::from_secs(5)).expect("initial confirm/touchpad");
            match quicktest_current_event(&ctx, ev).expect("current quicktest epoch") {
                PadEvent::ConfirmDown(true, Some(_), _) => saw_confirm = true,
                PadEvent::Touchpads(pads) if pads[0].down => saw_touch = true,
                _ => {}
            }
        }
        gate.lock().retire(Some(11));
        send.send(wrap(make_frame(make_pad(11, confirm_bit, true)))).unwrap();
        let (mut cancelled_confirm, mut cancelled_touch) = (false, false);
        while !(cancelled_confirm && cancelled_touch) {
            let ev = rx.recv_timeout(Duration::from_secs(5)).expect("quicktest cancel events");
            let inner = quicktest_current_event(&ctx, ev).expect("new quicktest epoch admits cancel");
            match inner {
                PadEvent::ConfirmDown(false, None, _) => cancelled_confirm = true,
                PadEvent::CancelTouchpads => cancelled_touch = true,
                PadEvent::ConfirmDown(true, _, _) => panic!("retired source must not re-arm confirm"),
                PadEvent::Touchpads(pads) if pads[0].down || pads[0].click => {
                    panic!("retired source must not re-arm touchpad while still held");
                }
                _ => {}
            }
        }
        drop(send);
        reader.join().unwrap();
        for ev in rx.try_iter() {
            let Some(inner) = quicktest_current_event(&ctx, ev) else { continue; };
            assert!(
                !matches!(inner, PadEvent::ConfirmDown(..) | PadEvent::CancelTouchpads),
                "unexpected post-cancel event after quicktest retirement"
            );
            assert!(
                !matches!(inner, PadEvent::Touchpads(pads) if pads[0].down || pads[0].click),
                "unexpected held touchpad after quicktest retirement"
            );
        }
    }

    // 2. Focus loss (focus.stamp() != seen_focus) and sleep/output-gate
    // transitions emit ConfirmDown(false, None, _) and CancelTouchpads.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        // 2a. Focus loss while confirm + touchpad are held.
        let ctx = egui::Context::default();
        let focus = PadFocus::default();
        ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, focus.clone()));
        let (send, frames) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let reader_ctx = ctx.clone();
        let reader = std::thread::spawn(move || read_pads(frames, tx, reader_ctx));
        send.send((InputStamp::default(), make_frame(make_pad(7, 0, false)))).unwrap();
        send.send((InputStamp::default(), make_frame(make_pad(7, confirm_bit, true)))).unwrap();
        let (mut saw_confirm, mut saw_touch) = (false, false);
        while !(saw_confirm && saw_touch) {
            match rx.recv_timeout(Duration::from_secs(5)).expect("focus initial confirm/touch") {
                PadEvent::ConfirmDown(true, Some(_), _) => saw_confirm = true,
                PadEvent::Touchpads(pads) if pads[0].down => saw_touch = true,
                _ => {}
            }
        }
        assert!(focus.set(false));
        send.send((InputStamp::default(), make_frame(make_pad(7, confirm_bit, true)))).unwrap();
        let (mut cancelled_confirm, mut cancelled_touch) = (false, false);
        while !(cancelled_confirm && cancelled_touch) {
            match rx.recv_timeout(Duration::from_secs(5)).expect("focus-loss cancel events") {
                PadEvent::ConfirmDown(false, None, _) => cancelled_confirm = true,
                PadEvent::CancelTouchpads => cancelled_touch = true,
                PadEvent::ConfirmDown(false, Some(_), _) => {
                    panic!("focus loss must emit cancellation (tap=None), not a short tap");
                }
                _ => {}
            }
        }
        assert!(focus.set(true));
        send.send((InputStamp::default(), make_frame(make_pad(7, confirm_bit, true)))).unwrap();
        send.send((InputStamp::default(), make_frame(make_pad(7, 0, false)))).unwrap();
        drop(send);
        reader.join().unwrap();
        for ev in rx.try_iter() {
            assert!(
                !matches!(ev, PadEvent::ConfirmDown(..) | PadEvent::CancelTouchpads),
                "still-held pad across focus loss/refocus must not re-arm or double-cancel"
            );
            assert!(
                !matches!(ev, PadEvent::Touchpads(pads) if pads[0].down || pads[0].click),
                "still-held touchpad across focus loss/refocus must stay masked"
            );
        }

        // 2b. Sleep / resume output gate transition while confirm + touchpad are held.
        use crate::odin_resume::Action;
        let ctx = egui::Context::default();
        let (input, publish) = Input::test_pair();
        ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, input.clone()));
        Input::install_output_gate(&ctx);
        let gate = Input::output_gate(&ctx).unwrap();
        let (send, frames) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let reader_ctx = ctx.clone();
        let reader = std::thread::spawn(move || read_pads(frames, tx, reader_ctx));
        send.send((gate.capture(&input), make_frame(make_pad(9, 0, false)))).unwrap();
        send.send((gate.capture(&input), make_frame(make_pad(9, confirm_bit, true)))).unwrap();
        let (mut saw_confirm, mut saw_touch) = (false, false);
        while !(saw_confirm && saw_touch) {
            match rx.recv_timeout(Duration::from_secs(5)).expect("sleep initial confirm/touch") {
                PadEvent::ConfirmDown(true, Some(_), _) => saw_confirm = true,
                PadEvent::Touchpads(pads) if pads[0].down => saw_touch = true,
                _ => {}
            }
        }
        publish(Action::PrepareForSleep);
        send.send((gate.capture(&input), make_frame(make_pad(9, confirm_bit, true)))).unwrap();
        publish(Action::Resume);
        Input::output_cleanup(&ctx, input.stamp());
        Input::output_witness(&ctx, input.stamp(), true, false);
        let ready = gate.capture(&input);
        send.send((ready, make_frame(make_pad(9, confirm_bit, true)))).unwrap();
        let (mut cancelled_confirm, mut cancelled_touch) = (false, false);
        while !(cancelled_confirm && cancelled_touch) {
            match rx.recv_timeout(Duration::from_secs(5)).expect("sleep-resume cancel events") {
                PadEvent::ConfirmDown(false, None, _) => cancelled_confirm = true,
                PadEvent::CancelTouchpads => cancelled_touch = true,
                PadEvent::ConfirmDown(false, Some(_), _) => {
                    panic!("sleep transition must emit cancellation (tap=None), not a short tap");
                }
                _ => {}
            }
        }
        drop(send);
        reader.join().unwrap();
        for ev in rx.try_iter() {
            assert!(
                !matches!(ev, PadEvent::ConfirmDown(..) | PadEvent::CancelTouchpads),
                "still-held pad across sleep/resume must not re-arm or double-cancel"
            );
            assert!(
                !matches!(ev, PadEvent::Touchpads(pads) if pads[0].down || pads[0].click),
                "still-held touchpad across sleep/resume must stay masked"
            );
        }
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w52_quicktest_touch_exit_retires_only_selected_physical_hold_until_release() {
    let sample = |id, buttons, lx| client::LauncherPadSample { id, buttons, lx, ..Default::default() };
    for repeat_level in [0, 1, 2] {
        let (first, repeat) = repeat_times(repeat_level);
        let now = Instant::now();
        let mut selected = HeldDirections::baseline(sample(11, 0, 0.0));
        let mut peer = HeldDirections::baseline(sample(22, 0, 0.0));
        let mut down = sample(11, BTN_DPAD_DOWN, 0.0);
        selected.suppress_held(&mut down);
        Navigation::default().update(&mut selected, &down, &mut Vec::new());
        assert_eq!(selected.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
        let mut other = sample(22, BTN_DPAD_RIGHT, 0.0);
        peer.suppress_held(&mut other);
        Navigation::default().update(&mut peer, &other, &mut Vec::new());
        assert_eq!(peer.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Right]);
        let peer_timer = peer.next;
        let mut held = HashMap::from([(11, selected), (22, peer)]);
        let sources = [11].into_iter().collect();
        // Touch return is not a physical B. The same source remains held
        // across the tester's 140ms quiet period and every repeat deadline.
        let raw = client::LauncherPadFrame { connected: 2, pads: vec![
            sample(11, BTN_DPAD_DOWN, 0.95), sample(22, BTN_DPAD_RIGHT, 0.0)] };
        rebaseline_quicktest_sources(&mut held, &sources, Some(&raw));
        assert_eq!(held[&22].next, peer_timer, "nonselected device not rebaselined");
        let selected = held.get_mut(&11).unwrap();
        for ms in [140, 260, 350, 480, 900] {
            let mut raw = sample(11, BTN_DPAD_DOWN, 0.95);
            selected.suppress_held(&mut raw);
            assert_eq!(raw.buttons & BTN_DPAD_DOWN, 0);
            Navigation::default().update(selected, &raw, &mut Vec::new());
            assert!(selected.due(now + Duration::from_millis(ms), first, repeat).next().is_none());
        }
        // Real digital release does not require an anomalous stick to go
        // exactly to zero; the old analog level remains independently masked.
        let mut release = sample(11, 0, 0.95);
        selected.suppress_held(&mut release);
        Navigation::default().update(selected, &release, &mut Vec::new());
        assert_eq!(release.lx, 0.0);
        let mut new_edge = sample(11, BTN_DPAD_DOWN, 0.95);
        selected.suppress_held(&mut new_edge);
        assert_eq!(new_edge.buttons & BTN_DPAD_DOWN, BTN_DPAD_DOWN);
        assert_eq!(new_edge.lx, 0.0);
        Navigation::default().update(selected, &new_edge, &mut Vec::new());
        assert_eq!(selected.due(now + Duration::from_secs(1), first, repeat).collect::<Vec<_>>(), [Dir::Down]);
        assert_eq!(held.get_mut(&22).unwrap().due(now + first, first, repeat).collect::<Vec<_>>(), [Dir::Right]);
        // Hotplug with a different native generation cannot inherit 11's
        // fence, nor can a late release request create a missing source.
        held.remove(&11);
        let replacement = client::LauncherPadFrame { connected: 2, pads: vec![
            sample(33, BTN_DPAD_DOWN, 0.0), sample(22, BTN_DPAD_RIGHT, 0.0)] };
        rebaseline_quicktest_sources(&mut held, &sources, Some(&replacement));
        assert!(!held.contains_key(&11) && !held.contains_key(&33));
    }
}

#[cfg(test)]
#[test]
fn w38_standalone_x_hold_carries_the_original_press_and_never_transfers() {
    let sample = |id, buttons| client::LauncherPadSample { id, buttons, ..Default::default() };
    let current = |pads: &[_]| OskXHold::sole_unmodified_x(pads);
    let mut hold = OskXHold::default();

    assert!(matches!(hold.envelope(Press::X, Some(1), current(&[sample(1, 0)])), PadEvent::Press(Press::X)));
    assert!(matches!(hold.envelope(Press::ToggleOsk, Some(1), current(&[sample(1, BTN_X | BTN_GUIDE)])),
        PadEvent::Press(Press::ToggleOsk)));
    assert!(matches!(hold.envelope(Press::X, Some(2), current(&[sample(1, BTN_X)])), PadEvent::Press(Press::X)));
    let one = current(&[sample(1, BTN_X)]);
    assert!(matches!(hold.envelope(Press::X, Some(1), one), PadEvent::OskHeldXPress));
    assert!(!hold.cancel_if_lost(one));
    assert!(hold.cancel_if_lost(current(&[sample(1, BTN_X), sample(2, BTN_X)])));
    assert!(!hold.cancel_if_lost(current(&[sample(2, BTN_X)])));
    assert!(hold.owner.is_none(), "another held level cannot inherit the old admission");
    assert!(matches!(hold.envelope(Press::X, Some(2), current(&[sample(2, BTN_X)])), PadEvent::OskHeldXPress));
    assert!(hold.cancel_if_lost(current(&[sample(2, BTN_X | BTN_GUIDE)])));
    assert!(matches!(hold.envelope(Press::X, Some(2), current(&[sample(2, BTN_X)])), PadEvent::OskHeldXPress));
    assert!(hold.cancel_if_lost(current(&[])), "disconnect cannot deliver an edit");
}

#[cfg(test)]
#[test]
fn w24_force_quit_physical_receipt_requires_exact_source_and_all_neutral() {
    let frame = |buttons, other| client::LauncherPadFrame {
        connected: 2,
        pads: vec![client::LauncherPadSample { id: 7, buttons, ..Default::default() },
                   client::LauncherPadSample { id: 9, buttons: other, ..Default::default() }],
    };
    let mut proof = ForceQuitProof::default();
    assert!(proof.begin(7, false, &frame(BTN_GUIDE, 0)).is_none());
    let Some(ForceQuitEvent::Prompt(first)) = proof.begin(7, false, &frame(BTN_GUIDE | BTN_B, BTN_A)) else { panic!() };
    assert!(proof.observe(&frame(BTN_B, 0), true).is_none());
    assert!(proof.observe(&frame(BTN_GUIDE, 0), true).is_none());
    assert!(proof.observe(&frame(0, BTN_A), true).is_none());
    assert_eq!(proof.observe(&frame(0, 0), true), Some(ForceQuitEvent::Neutral(first)));
    assert!(proof.observe(&frame(BTN_A, 0), true).is_none());
    assert_eq!(proof.observe(&frame(BTN_GUIDE, 0), true), Some(ForceQuitEvent::Revoked(first)));
    let Some(ForceQuitEvent::Prompt(second)) = proof.begin(7, true, &frame(BTN_GUIDE | BTN_A, 0)) else { panic!() };
    assert_ne!(first, second);
    let mut replacement = frame(0, 0);
    replacement.pads[0].id = 8;
    assert_eq!(proof.observe(&replacement, true), Some(ForceQuitEvent::Revoked(second)));
    let Some(ForceQuitEvent::Prompt(third)) = proof.begin(7, false, &frame(BTN_GUIDE | BTN_B, 0)) else { panic!() };
    assert_eq!(proof.observe(&frame(0, 0), false), Some(ForceQuitEvent::Revoked(third)));
    assert!(proof.observe(&frame(0, 0), true).is_none());
}

/// Which keys stand for which presses. `typing`: letters go to a text box,
/// so only keys that aren't text count. Back is Esc only, like Steam's Big
/// Picture: Backspace deletes in a text box (see [`super::osk::edit_physical`]) and does
/// nothing anywhere else, so deleting can never leave a page.
pub fn key_map(typing: bool) -> Vec<(Key, Press)> {
    let mut map = vec![
        (Key::ArrowUp, Press::Move(Dir::Up)),
        (Key::ArrowDown, Press::Move(Dir::Down)),
        (Key::ArrowLeft, Press::Move(Dir::Left)),
        (Key::ArrowRight, Press::Move(Dir::Right)),
        (Key::Enter, Press::A),
        (Key::Escape, Press::B),
        (Key::PageUp, Press::Lb),
        (Key::PageDown, Press::Rb),
        (Key::F1, Press::Start),
        (Key::F2, Press::QuickAccess),
        (Key::Home, Press::Guide),
    ];
    if !typing {
        map.extend([
            (Key::Space, Press::A),
            (Key::Q, Press::Lb),
            (Key::E, Press::Rb),
            (Key::X, Press::X),
            (Key::Y, Press::Y),
            (Key::M, Press::Start),
            (Key::OpenBracket, Press::Lt),
            (Key::CloseBracket, Press::Rt),
            // WASD moves too.
            (Key::W, Press::Move(Dir::Up)),
            (Key::S, Press::Move(Dir::Down)),
            (Key::A, Press::Move(Dir::Left)),
            (Key::D, Press::Move(Dir::Right)),
        ]);
    }
    map
}

/// Read only an unmodified physical down edge. Repeats can't reopen menus.
pub(super) fn take_footer_key(ctx: &egui::Context, target: Key) -> bool {
    ctx.input_mut(|i| {
        let mut pressed = false;
        i.events.retain(|event| {
            if let egui::Event::Key { key, pressed: true, repeat, modifiers, .. } = event
                && *key == target && *modifiers == Modifiers::NONE
            {
                pressed |= !*repeat;
                return false;
            }
            true
        });
        pressed
    })
}

#[cfg(test)]
#[test]
fn w195_gap6_auto_requires_a_real_f_edge_and_returns_to_pad() {
    use super::BigPicture;
    let mut bp = BigPicture::default();
    assert!(!bp.gap6_keyboard_hints(ButtonHintMode::Auto));
    bp.gap6_keyboard_edge();
    assert!(bp.gap6_keyboard_hints(ButtonHintMode::Auto));
    assert!(!bp.gap6_keyboard_hints(ButtonHintMode::Controller));
    bp.queued.push(Press::A);
    let _ = bp.drain_presses(Vec::new(),1.0);
    assert!(!bp.gap6_keyboard_hints(ButtonHintMode::Auto));
    // Ordinary keyboard navigation does not reactivate the reference mode.
    let _ = bp.drain_presses(vec![Press::B],2.0);
    assert!(!bp.gap6_keyboard_hints(ButtonHintMode::Auto));
    assert!(bp.gap6_keyboard_hints(ButtonHintMode::Keyboard));
}

#[cfg(test)]
#[test]
fn w181_footer_bindings_are_contextual() {
    use super::{BigPicture, Page, Tab};
    assert_eq!(BigPicture::footer_bindings(&Page::Tab(Tab::Library)), &[(Key::F3, Press::X), (Key::F4, Press::Start)]);
    assert_eq!(BigPicture::footer_bindings(&Page::Tab(Tab::Home)), &[(Key::F3, Press::Guide), (Key::F9, Press::Start)]);
    assert_eq!(BigPicture::footer_bindings(&Page::Game(1)), &[(Key::F9, Press::Start)]);
    assert!(BigPicture::footer_bindings(&Page::Settings).is_empty());
}

pub fn keyboard(ctx: &egui::Context, typing: bool) -> Vec<Press> {
    keyboard_with_draft(ctx, typing, false, false)
}

#[derive(Clone, Copy, Default)]
struct QuickChatHome {
    editor_frame: Option<u64>,
    held: bool,
}

fn home_event(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Key { key: Key::Home, .. })
}

/// Reserve the original Home for the current private editor, not a virtual
/// Guide. Never reinsert an event: the editor must see Home/Text in native
/// order. After ownership is lost, retire the old frame and any held repeat
/// before the ordinary keyboard Guide mapping is allowed to see a fresh edge.
pub(super) fn route_quick_chat_home(ctx: &egui::Context, editor_owns: bool) -> bool {
    if ctx.viewport_id() != egui::ViewportId::ROOT {
        return false;
    }
    let id = egui::Id::unique("w52-quick-chat-home-root");
    let frame = ctx.cumulative_frame_nr();
    let first = ctx.current_pass_index() == 0;
    let live = editor_owns && first && !ctx.will_discard();
    let mut state = ctx.data(|d| d.get_temp::<QuickChatHome>(id)).unwrap_or_default();
    if !editor_owns && !state.held && state.editor_frame != Some(frame) {
        return false;
    }

    ctx.input_mut(|input| {
        if editor_owns && first {
            state.editor_frame = Some(frame);
            state.held = input.key_down(Key::Home);
        }
        let replay = state.editor_frame == Some(frame);
        let mut fresh_root = false;
        if !live {
            input.events.retain(|event| {
                let egui::Event::Key { key: Key::Home, pressed, repeat, .. } = event else {
                    return true;
                };
                // A new down after a release can also occur within a single
                // RawInput batch. egui marks held downs as repeat.
                fresh_root |= !editor_owns && !replay && first && *pressed && !*repeat;
                fresh_root
            });
        }
        // Only the processed event stream owns the edit or new press. Retire
        // the raw mirror so it cannot be read again across an owner change.
        input.raw.events.retain(|event| !home_event(event));
        if !editor_owns && first {
            state.held &= input.key_down(Key::Home) && !fresh_root;
        }
    });
    ctx.data_mut(|d| d.insert_temp(id, state));
    editor_owns
}

pub(super) fn keyboard_root(ctx: &egui::Context, typing: bool, editor_home: bool) -> Vec<Press> {
    keyboard_with_draft(ctx, typing, false, editor_home)
}

/// Negative by default: a mapped ROOT action's source flag is not a key
/// edge. Only this foreground Cloud route may attach raw key evidence.
#[derive(Clone, Copy, Default)]
pub(super) struct CloudReviewKeyEdges {
    confirm: bool,
    back: bool,
    repeated_back: bool,
}

impl CloudReviewKeyEdges {
    fn from_root(ctx: &egui::Context) -> Self {
        let mut keys = Self::default();
        if ctx.viewport_id() != egui::ViewportId::ROOT
            || ctx.current_pass_index() != 0 || ctx.will_discard()
        {
            return keys;
        }
        ctx.input(|i| {
            for event in &i.events {
                let egui::Event::Key { key, modifiers, pressed: true, repeat, .. } = event
                    else { continue };
                if *modifiers != Modifiers::NONE { continue; }
                match key {
                    Key::Enter => keys.confirm |= !*repeat,
                    Key::Escape => {
                        keys.back |= !*repeat;
                        keys.repeated_back |= *repeat;
                    }
                    _ => {}
                }
            }
        });
        keys
    }

    pub(super) fn preferred_root_back(self, presses: &[(Press, bool)]) -> Option<(Press, bool)> {
        let mut back = presses.iter().copied().filter(|(p, _)| *p == Press::B);
        let first = back.next()?;
        if !first.1 || self.back { Some(first) } else {
            Some(back.find(|(_, keyboard)| !keyboard).unwrap_or(first))
        }
    }

    /// Translate ROOT's (press, keyboard source) into the review presenter's
    /// (press, repeat/unproven) immediately before leaving ROOT's gates.
    pub(super) fn into_review_presses(
        self, presses: Vec<(Press, bool)>,
    ) -> Vec<(Press, bool)> {
        presses.into_iter().map(|(press, from_keyboard)| {
            let repeated = from_keyboard && match press {
                Press::A => !self.confirm,
                Press::B => !self.back,
                _ => true,
            };
            (press, repeated)
        }).collect()
    }
}

pub(super) fn keyboard_cloud_review(
    ctx: &egui::Context, typing: bool, editor_home: bool,
) -> (Vec<Press>, CloudReviewKeyEdges) {
    let keys = CloudReviewKeyEdges::from_root(ctx);
    let mut mapped = keyboard_root(ctx, typing, editor_home);
    if keys.repeated_back && !mapped.contains(&Press::B) {
        // ARM64 strips non-navigation compositor repeats. Preserve an exact
        // repeated Escape solely as a veto, not a second Back commitment.
        mapped.push(Press::B);
    }
    (mapped, keys)
}

/// A focused Web OSK gets the actual Enter edge, never a simulated pad A
/// that would activate whichever cap happens to be highlighted, and never
/// lets `F1`/`Home` hijack QAM via Left Menu.
#[cfg(any(target_os = "linux", test))]
pub(super) fn keyboard_for_web_draft(ctx: &egui::Context) -> Vec<Press> {
    keyboard_with_draft(ctx, true, true, true)
}

/// Scrub trailing physical text/Enter/shortcut keys during the brief post-close
/// shield window after a Decky `WebInput` closes or revokes, while keeping `F2`
/// (`Press::QuickAccess`) responsive.
#[cfg(any(target_os = "linux", test))]
pub(super) fn keyboard_post_close_drain(ctx: &egui::Context) -> Vec<Press> {
    let mut out = Vec::new();
    ctx.input_mut(|i| {
        if i.consume_key(Modifiers::NONE, Key::F2) {
            out.push(Press::QuickAccess);
        }
        i.events.retain(|event| {
            !matches!(
                event,
                egui::Event::Text(_)
                    | egui::Event::Ime(_)
                    | egui::Event::Key {
                        key: Key::Enter
                            | Key::Backspace
                            | Key::Delete
                            | Key::Space
                            | Key::M
                            | Key::F1
                            | Key::Home
                            | Key::E
                            | Key::Q
                            | Key::W
                            | Key::A
                            | Key::S
                            | Key::D
                            | Key::X
                            | Key::Y
                            | Key::OpenBracket
                            | Key::CloseBracket,
                        ..
                    }
            )
        });
    });
    out
}

fn keyboard_with_draft(ctx: &egui::Context, typing: bool, reserve_enter: bool, reserve_home: bool) -> Vec<Press> {
    let mut out = Vec::new();
    ctx.input_mut(|i| {
        let mut map = key_map(typing);
        map.retain(|(key, _)| {
            !(reserve_enter && matches!(key, Key::Enter | Key::F1) || reserve_home && *key == Key::Home)
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        // The compositor can continue repeating a pre-sleep key. Preserve
        // navigation and text repeats without replaying one-shot actions.
        i.events.retain(|event| !matches!(event, egui::Event::Key {
            key, pressed: true, repeat: true, modifiers, ..
        } if modifiers.matches_logically(Modifiers::NONE)
            && map.iter().any(|(k, p)| k == key && !matches!(p, Press::Move(_)))));
        for (key, press) in map {
            if i.consume_key(Modifiers::NONE, key) {
                out.push(press);
            }
        }
        // egui logical matching can ignore extra modifiers. Keep ordinary
        // Tab/LB/RB exact and leave editor Shift+Tab with its focus owner.
        let mut shifted = false;
        let mut plain = false;
        i.events.retain(|event| {
            let egui::Event::Key { key: Key::Tab, pressed: true, modifiers, .. } = event else { return true; };
            if *modifiers == Modifiers::SHIFT && !typing && !reserve_enter {
                shifted = true; false
            } else if *modifiers == Modifiers::NONE {
                plain = true; false
            } else { true }
        });
        if shifted { out.push(Press::Lb); }
        if plain { out.push(Press::Rb); }
    });
    out
}

/// Synthetic, deterministic replay from the actual per-controller classifier.
#[cfg(test)]
pub(super) fn m43g_sheet_events() -> (impl Sized, PadEvent, PadEvent) {
    let mut pad = HeldDirections::default();
    let mut presses = Vec::new();
    let t = Instant::now();
    let sample = |buttons| client::LauncherPadSample { id: 23, buttons, ..Default::default() };
    pad.update_sample_with_swap_at(&sample(BTN_GUIDE), &mut presses, false, t);
    assert!(pad.due_chords(t + CHORD_SHEET_HOLD_DELAY - Duration::from_millis(1)).is_empty());
    assert!(pad.shown_guide_hold().is_none());
    assert!(pad.due_chords(t + CHORD_SHEET_HOLD_DELAY).is_empty());
    let published = pad.shown_guide_hold().expect("the actual long-hold deadline must show the sheet");
    let mut edges = SheetZoomEdges::default();
    let before = pad.shown_guide_hold();
    pad.update_sample_with_swap_at(&sample(BTN_GUIDE | BTN_LB), &mut presses, false,
        t + CHORD_SHEET_HOLD_DELAY + Duration::from_millis(1));
    edges.observe(before, &presses);
    let chord = edges.event(Some(&published)).expect("fresh LB must keep its source");
    assert!(edges.event(Some(&published)).is_none());
    assert!(pad.shown_guide_hold().is_none());
    (pad, PadEvent::GuideChordSheet(true, Some(published)), chord)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qa102_web_draft_keeps_raw_enter_out_of_pad_a_and_letters_out_of_nav() {
        use egui::Event;
        let edge = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false,
            modifiers: Modifiers::NONE };
        let raw = || egui::RawInput {
            events: vec![edge(Key::A), Event::Text("a".into()), edge(Key::Enter), edge(Key::F2)],
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut web_out = ctx.run_ui(raw(), |ui| {
            assert_eq!(keyboard_for_web_draft(ui.ctx()), [Press::QuickAccess]);
            assert!(ui.input(|i| i.events.contains(&edge(Key::Enter))));
            assert!(ui.input(|i| i.events.contains(&Event::Text("a".into()))));
        });
        textures.finish(&mut web_out);

        let native_ctx = egui::Context::default();
        let mut native_textures = crate::test_textures::FrameTextures::default();
        let mut native_out = native_ctx.run_ui(raw(), |ui| {
            assert!(keyboard(ui.ctx(), false).contains(&Press::A));
            assert!(!ui.input(|i| i.events.contains(&edge(Key::Enter))));
        });
        native_textures.finish(&mut native_out);
    }

    #[test]
    fn w52_primary_projection_fences_loss_and_held_momentum_not_fresh_tap() {
        use egui::{Event, PointerButton, Modifiers, TouchPhase, MouseWheelSource, pos2, vec2};
        let edge = |pressed| Event::PointerButton { pos: pos2(40.0, 40.0),
            button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let momentum = Event::MouseWheel { unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 18.0), phase: TouchPhase::Move, source: MouseWheelSource::Momentum,
            modifiers: Modifiers::NONE };
        assert_eq!(primary_projection(&[momentum.clone(), edge(true)], false).retired, None);
        assert_eq!(primary_projection(&[momentum.clone(), edge(false)], true).retired, Some(false));
        assert_eq!(primary_projection(&[edge(true), momentum.clone()], false).retired, Some(true));
        assert_eq!(primary_projection(&[edge(false), Event::PointerGone], true).retired, None);
        assert_eq!(primary_projection(&[Event::PointerGone, edge(false)], true).retired, Some(false));
        for events in [vec![Event::WindowFocused(false), edge(false)],
            vec![edge(false), Event::WindowFocused(false), Event::WindowFocused(true)]]
        {
            assert_eq!(primary_projection(&events, true).retired, Some(false));
        }
        assert_eq!(primary_projection(&[Event::PointerGone], false).retired, None);
        let end = Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(2),
            phase: TouchPhase::End, pos: pos2(40.0, 40.0), force: None };
        assert_eq!(primary_projection(&[end, Event::PointerGone, edge(false)], true).retired, None);
    }

    #[test]
    fn w52_primary_projection_retires_multifinger_replacement_and_unpaired_gone() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase, pos2};
        let p = pos2(40.0, 40.0);
        let edge = |pressed| Event::PointerButton {
            pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let touch = |device, id, phase| Event::Touch {
            device_id: egui::TouchDeviceId(device), id: egui::TouchId(id),
            phase, pos: p, force: None,
        };
        // A secondary native Start has not acquired a projected primary down.
        assert_eq!(primary_projection(&[touch(1, 2, TouchPhase::Start)], true).retired, Some(true));
        // A native End is not terminal proof if Gone arrives without its up.
        assert_eq!(primary_projection(&[touch(1, 1, TouchPhase::End), Event::PointerGone], true).retired, Some(true));
        // Even if one finger ends normally, another finger/device sharing the
        // batch cannot donate or replace the old focus owner's release.
        for events in [
            vec![touch(1, 1, TouchPhase::End), touch(1, 2, TouchPhase::Start), edge(false)],
            vec![edge(false), touch(1, 2, TouchPhase::Cancel), touch(1, 1, TouchPhase::End)],
            vec![touch(1, 1, TouchPhase::End), touch(2, 1, TouchPhase::End), edge(false)],
        ] {
            assert_eq!(primary_projection(&events, true).retired, Some(false));
        }
        assert_eq!(primary_projection(&[edge(false), edge(true)], true).retired, Some(true));
        assert_eq!(primary_projection(&[edge(true), edge(true), edge(false)], false).retired, Some(false));
        assert_eq!(primary_projection(&[
            edge(true), touch(1, 1, TouchPhase::Start), touch(1, 1, TouchPhase::End),
            Event::PointerGone, edge(false),
        ], false).retired, None);
    }

    #[test]
    fn w40_c48_decky_return_retires_keyboard_pointer_release_and_wheel() {
        use egui::{Event, Modifiers, PointerButton, pos2};
        let t = Instant::now();
        let key = |key, pressed, repeat| Event::Key { key, physical_key: None,
            pressed, repeat, modifiers: Modifiers::NONE };
        let pointer = |pressed| Event::PointerButton {
            pos: pos2(64.0, 64.0), button: PointerButton::Primary, pressed,
            modifiers: Modifiers::NONE,
        };
        let mut shield = NativeDeckyInputDrain::default();
        let mut outgoing = vec![key(Key::Enter, true, false), pointer(true)];
        shield.prepare_raw(&mut outgoing, t);
        assert_eq!(outgoing.len(), 2);
        shield.arm(t);
        let late = t + Duration::from_secs(1);
        let mut repeat_and_wheel = vec![
            key(Key::Enter, true, true),
            Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, 14.0),
                phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Momentum,
                modifiers: Modifiers::NONE },
            Event::Text("old".to_owned()), key(Key::F2, true, false), key(Key::F2, true, false),
        ];
        shield.prepare_raw(&mut repeat_and_wheel, late);
        assert_eq!(repeat_and_wheel, [key(Key::F2, true, false)]);
        assert_eq!(shield.finish_paint(late, false), Some(NATIVE_DECKY_QUIET));

        let after_wheel = late + NATIVE_DECKY_QUIET;
        shield.prepare_raw(&mut Vec::new(), after_wheel);
        assert_eq!(shield.finish_paint(after_wheel, false), None);
        assert!(shield.blocked(), "elapsed time without raw release isn't neutral");
        let mut release = vec![pointer(false), key(Key::Enter, false, false), key(Key::F2, false, false)];
        shield.prepare_raw(&mut release, after_wheel);
        assert!(matches!(&release[0], Event::PointerButton { pos, pressed: false, .. }
            if *pos == pos2(-100.0, -100.0)));
        assert_eq!(shield.finish_paint(after_wheel, false), Some(Duration::ZERO));
        assert!(shield.blocked(), "release paint itself must be inert");
        shield.prepare_raw(&mut Vec::new(), after_wheel);
        assert_eq!(shield.finish_paint(after_wheel, false), None);
        assert!(!shield.blocked());
        let mut fresh = vec![pointer(true), key(Key::Enter, true, false)];
        shield.prepare_raw(&mut fresh, after_wheel);
        assert_eq!(fresh, [pointer(true), key(Key::Enter, true, false)]);
    }

    #[test]
    fn w40_c48_decky_return_drains_flattened_pad_repeats_but_not_explicit_qam() {
        let t = Instant::now();
        let mut shield = NativeDeckyInputDrain::default();
        shield.arm(t);
        let tail = [Press::A, Press::B, Press::Guide, Press::Start,
            Press::Move(Dir::Down), Press::Scroll(1), Press::Rt];
        for press in tail {
            assert!(!shield.permits(press, false, t));
        }
        assert!(shield.permits(Press::QuickAccess, false, t));
        let during = t + Duration::from_millis(380);
        shield.observe_presses(&tail, during);
        assert_eq!(shield.finish_paint(t + NATIVE_DECKY_QUIET, false), Some(Duration::from_millis(380)));
        let next = during + NATIVE_DECKY_QUIET;
        assert_eq!(shield.finish_paint(next, true), Some(Duration::ZERO));
        assert!(shield.blocked());
        assert_eq!(shield.finish_paint(next, false), None);
        for press in tail {
            assert!(shield.permits(press, true, next));
        }
        assert!(shield.permits(Press::B, false, next));
        assert!(shield.permits(Press::Start, false, next));
        let old_guide = t + Duration::from_secs(2);
        assert!(!shield.permits(Press::Guide, false, old_guide));
        assert!(shield.permits(Press::QuickAccess, false, old_guide));
        assert!(shield.permits(Press::Guide, false, t + NATIVE_DECKY_GUIDE_TAIL));
    }

    #[test]
    fn confirm_requires_a_single_continuous_owner_and_an_actual_edge() {
        let now = Instant::now();
        let sample = |id, buttons| client::LauncherPadSample { id, buttons, ..Default::default() };
        let mut hold = ConfirmHold::default();
        for end in [
            vec![sample(1, BTN_A), sample(2, BTN_A)],
            vec![sample(2, BTN_A)],
            vec![sample(1, BTN_GUIDE | BTN_A)],
            vec![],
        ] {
            let mut presses = vec![Press::A];
            assert!(matches!(hold.update(&[sample(1, BTN_A)], BTN_A, &mut presses, now),
                Some(PadEvent::ConfirmDown(true, Some(_), _))));
            assert_eq!(presses, [Press::A]);
            let mut overlap = vec![Press::A, Press::B];
            assert!(matches!(hold.update(&end, BTN_A, &mut overlap, now), Some(PadEvent::ConfirmDown(false, None, _))));
            assert_eq!(overlap, [Press::B]);
            assert!(hold.update(&[sample(2, BTN_A)], BTN_A, &mut vec![], now).is_none());
            assert!(hold.update(&[sample(1, 0), sample(2, 0)], BTN_A, &mut vec![], now).is_none());
        }
    }

    #[test]
    fn overlapping_confirm_sources_need_a_neutral_frame_before_another_owner() {
        let mut hold = ConfirmHold::default();
        let now = Instant::now();
        let a = client::LauncherPadSample { id: 1, buttons: BTN_A, ..Default::default() };
        let b = client::LauncherPadSample { id: 2, ..a };
        for frame in [vec![a, b], vec![a], vec![b]] {
            let mut presses = vec![Press::A];
            assert!(hold.update(&frame, BTN_A, &mut presses, now).is_none());
            assert!(presses.is_empty());
        }
        assert!(hold.update(&[], BTN_A, &mut vec![], now).is_none());
        assert!(matches!(hold.update(&[a], BTN_A, &mut vec![Press::A], now), Some(PadEvent::ConfirmDown(true, Some(_), _))));
    }

    #[test]
    fn unrelated_hotplug_preserves_a_real_tap_but_remapping_cancels_it() {
        let mut hold = ConfirmHold::default();
        let now = Instant::now();
        let a = client::LauncherPadSample { id: 7, buttons: BTN_B, ..Default::default() };
        let b = client::LauncherPadSample { id: 9, ..Default::default() };
        for bit in [BTN_B, BTN_A] {
            assert!(hold.update(&[a], BTN_B, &mut vec![Press::A], now).is_some());
            assert!(hold.update(&[b, a], BTN_B, &mut vec![], now).is_none());
            let up = client::LauncherPadSample { buttons: 0, ..a };
            let Some(PadEvent::ConfirmDown(false, tap, _)) = hold.update(&[up], bit, &mut vec![], now) else { panic!() };
            assert_eq!(tap, (bit == BTN_B).then_some(now));
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn reattached_pad_blocks_both_reports_of_held_quick_access() {
        let sample = |buttons, misc| client::LauncherPadSample { id: 7, buttons, misc, ..Default::default() };
        let chord = sample(BTN_GUIDE | BTN_A, false);
        let misc = sample(0, true);
        let both = sample(chord.buttons, true);
        for (first, second) in [(chord, both), (misc, both), (misc, chord), (chord, misc)] {
            let mut pad = HeldDirections::baseline(first);
            let mut out = Vec::new();
            for mut raw in [first, second, both, sample(BTN_A, false), sample(0, false)] {
                pad.suppress_held(&mut raw);
                pad.update_sample(&raw, &mut out);
                assert!(out.is_empty(), "{first:?} then {second:?}: {out:?}");
            }
            let mut fresh = both;
            pad.suppress_held(&mut fresh);
            pad.update_sample(&fresh, &mut out);
            assert_eq!(out, [Press::QuickAccess]);
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn w52_rejoined_quick_alias_waits_for_joint_neutral_and_keeps_peer_independent() {
        let raw = |id, buttons, misc| client::LauncherPadSample {id,buttons,misc,..Default::default()};
        let step = |pad: &mut HeldDirections, mut raw| {
            let mut out = Vec::new();
            pad.suppress_held(&mut raw);
            pad.update_sample_with_swap(&raw,&mut out,false);
            out
        };
        for first in [raw(7,0,true), raw(7,BTN_GUIDE|BTN_A,false)] {
            let mut pad=HeldDirections::baseline(first);
            let mut peer=HeldDirections::default();
            for sample in [first,raw(7,BTN_GUIDE,false),raw(7,BTN_A,false),
                raw(7,0,true),raw(7,BTN_GUIDE|BTN_A,false),raw(7,BTN_A,false)] {
                assert!(step(&mut pad,sample).is_empty(),"{first:?} {sample:?}");
            }
            // Focus/input scope retired while only the old South tail stays.
            pad.rebaseline(raw(7,BTN_A,false));
            assert!(step(&mut pad,raw(7,BTN_GUIDE,false)).is_empty());
            assert_eq!(step(&mut peer,raw(8,0,true)),[Press::QuickAccess]);
            assert!(step(&mut pad,raw(7,0,false)).is_empty());
            assert!(step(&mut pad,raw(7,BTN_GUIDE,false)).is_empty());
            assert_eq!(step(&mut pad,raw(7,0,false)),[Press::Guide]);
            assert_eq!(step(&mut pad,raw(7,BTN_GUIDE|BTN_A,true)),[Press::QuickAccess]);
            assert!(step(&mut pad,raw(7,0,false)).is_empty());
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn replacement_shortcut_cannot_wake_or_silence_another_pad() {
        let (send, frames) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let pad = |id, buttons, misc| client::LauncherPadSample { id, buttons, misc, ..Default::default() };
        let idle = pad(1, 0, false);
        for pads in [
            [idle, pad(2, 0, false)],
            [idle, pad(3, 0, true)],
            [idle, pad(3, BTN_GUIDE, true)],
            [pad(1, 0, true), pad(3, BTN_GUIDE | BTN_A | BTN_Y, true)],
            [idle, pad(3, 0, false)],
            [idle, pad(3, BTN_GUIDE | BTN_X, false)],
        ] {
            send.send((InputStamp::default(), LauncherPadFrame { connected: 2, pads: pads.to_vec() })).unwrap();
        }
        drop(send);
        read_pads(frames, tx, egui::Context::default());
        let presses: Vec<_> = rx.try_iter().filter_map(|e| match e {
            PadEvent::Press(p) => Some(p),
            _ => None,
        }).collect();
        assert_eq!(presses, [Press::QuickAccess, Press::Y, Press::ToggleOsk]);
    }


    #[test]
    fn duplicate_shortcut_reports_are_local_to_one_pad() {
        let both = client::LauncherPadSample { misc: true, buttons: BTN_GUIDE | BTN_A, ..Default::default() };
        let mut pad = HeldDirections::default();
        let mut out = vec![Press::QuickAccess];
        pad.update_sample(&both, &mut out);
        pad.update_sample(&both, &mut out);
        assert_eq!(out, [Press::QuickAccess, Press::QuickAccess]);
        pad.update_sample(&Default::default(), &mut out);
        pad.update_sample(&client::LauncherPadSample { buttons: 0, ..both }, &mut out);
        pad.update_sample(&both, &mut out);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn w50_trigger_does_not_borrow_another_controller_contact() {
        let mut first = client::LauncherPadSample { id:1,..Default::default() };
        first.touchpads[0].down = true;
        let second = client::LauncherPadSample { id:2,..Default::default() };
        let mut source = PadTouches::default();
        assert!(matches!(source.update(&[first,second]),Some(PadEvent::Touchpads(_))));
        assert!(!source.cancel_foreign_trigger(&[first,second],1,false));
        assert!(source.cancel_foreign_trigger(&[first,second],2,false));
        assert!(source.update(&[first,second]).is_none());
        assert!(source.update(&[first,second]).is_none());
        first.touchpads = Default::default();
        assert!(source.update(&[first,second]).is_none());
        first.touchpads[0].down = true;
        assert!(matches!(source.update(&[first,second]),Some(PadEvent::Touchpads(_))));
        assert!(source.cancel_foreign_trigger(&[first,second],1,true));
        assert!(source.update(&[first,second]).is_none());
    }

    #[test]
    fn touch_disconnect_and_source_changes_are_not_releases_or_fresh_clicks() {
        let mut first = client::LauncherPadSample { id: 1, ..Default::default() };
        first.touchpads[0].click = true;
        let second = client::LauncherPadSample { id: 2, ..first };
        let mut source = PadTouches::default();
        for other in [vec![], vec![second], vec![second, first]] {
            assert!(matches!(source.update(&[first]), Some(PadEvent::Touchpads(_))));
            assert!(source.update(&[first]).is_none());
            assert!(matches!(source.update(&other), Some(PadEvent::CancelTouchpads)));
            if !other.is_empty() {
                assert!(source.update(&[second]).is_none());
            }
            assert!(source.update(&[]).is_none());
        }
        assert!(source.update(&[first]).is_some());
        first.touchpads = Default::default();
        assert!(matches!(source.update(&[first]), Some(PadEvent::Touchpads(_))));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn refocus_without_a_sample_is_a_new_boundary() {
        let focus = PadFocus::default();
        let original = focus.stamp();
        assert!(!focus.set(true));
        assert!(focus.set(false));
        assert!(!focus.set(false));
        assert!(focus.set(true));
        assert_ne!(original, focus.stamp());
        let raw = client::LauncherPadSample { buttons: BTN_DPAD_UP | BTN_A, ry: 0.8, ..Default::default() };
        let mut state = HeldDirections::baseline(raw);
        let mut out = Vec::new();
        let mut sample = raw;
        sample.buttons |= BTN_B;
        state.suppress_held(&mut sample);
        state.update_sample(&sample, &mut out);
        assert_eq!(out, [Press::B]);
        assert_eq!(state.next_deadline(), None);
    }

    #[test]
    fn swapping_a_and_b() {
        assert_eq!(button_press(BTN_A, false), Some(Press::A));
        assert_eq!(button_press(BTN_B, false), Some(Press::B));
        assert_eq!(button_press(BTN_A, true), Some(Press::B));
        assert_eq!(button_press(BTN_B, true), Some(Press::A));
        // Only A and B swap.
        assert_eq!(button_press(BTN_X, true), Some(Press::X));
        // Guide works uniformly across both Windows and Linux.
        assert_eq!(button_press(BTN_GUIDE, true), Some(Press::Guide));
        assert_eq!(button_press(BTN_DPAD_UP, false), None);
    }

    #[test]
    fn w53_library_filter_x_retires_its_held_direction_and_not_other_sources() {
        use super::super::{BigPicture, nav_sound::PlaybackPolicy};
        let (first, repeat) = repeat_times(1);
        for queued_same_sample in [false, true] {
            let mut states = HashMap::<u32, HeldDirections>::new();
            let mut raw_sample = |id, buttons, at, sequence: &[Press]| {
                let sample = client::LauncherPadSample { id, buttons, ..Default::default() };
                let state = states.entry(id).or_default();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    let mut sample = sample;
                    state.suppress_held(&mut sample);
                    let mut nav = Navigation::default();
                    nav.update(state, &sample, &mut Vec::new());
                    nav.resolve(&mut states, sequence);
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                {
                    state.update_sample_with_swap_at(&sample, &mut Vec::new(), false, at);
                    if sequence.iter().copied().any(is_repeat_boundary) {
                        for state in states.values_mut() { state.cancel_repeats(); }
                    }
                }
                states.get_mut(&id).unwrap().due_navigation(at, first, repeat).collect::<Vec<_>>()
            };
            let mut bp = BigPicture::default();
            bp.toggle_library_filter_drawer(1.0);
            let initial = Instant::now();
            let base_focus = egui::Id::new("library-filter-base-anchor");
            bp.focus.current = Some(base_focus);
            let old = raw_sample(7, BTN_DPAD_DOWN, initial, &[]);
            assert_eq!((old[0].0, old[0].1), (Dir::Down, false));
            bp.library_filter_repeat_holds.observe(7, Dir::Down, old[0].2.clone());
            let mut at = initial + first;
            for _ in 0..8 {
                let repeats = raw_sample(7, BTN_DPAD_DOWN, at, &[]);
                assert_eq!((repeats[0].0, repeats[0].1), (Dir::Down, true));
                at += repeat;
            }
            let in_flight = if queued_same_sample {
                let mut moves = raw_sample(7, BTN_DPAD_DOWN | BTN_X, at, &[Press::X]);
                assert_eq!(moves.len(), 1);
                moves.pop()
            } else { None };
            assert!(bp.handle_library_filter_press_batch(
                &[(Press::X, false)], 2.0, PlaybackPolicy::SILENT));
            assert!(bp.library_filter_drawer.is_none());
            assert_eq!(bp.focus.current, Some(base_focus));
            if let Some((dir, repeated, hold)) = in_flight {
                assert_eq!(dir, Dir::Down);
                assert!(repeated && hold.retired(), "an in-flight packet keeps its retired hold");
            }
            at += repeat;
            assert!(raw_sample(7, BTN_DPAD_DOWN, at, &[]).is_empty());
            assert!(raw_sample(7, BTN_DPAD_DOWN, at + first, &[]).is_empty());

            // Unrelated fresh direction and a controller that never belonged
            // to this visit still work, even before the old pad releases.
            at += first + repeat;
            let other = raw_sample(9, BTN_DPAD_RIGHT, at, &[]);
            assert_eq!((other[0].0, other[0].1), (Dir::Right, false));
            assert!(!other[0].2.retired());
            assert!(!bp.handle_library_filter_press_batch(&[(Press::X, false)], 3.0, PlaybackPolicy::SILENT));
            let ordinary = raw_sample(9, BTN_DPAD_RIGHT, at + first, &[Press::X]);
            assert!(ordinary[0].1 && !ordinary[0].2.retired());

            at += first + repeat;
            assert!(raw_sample(7, 0, at, &[]).is_empty());
            let fresh = raw_sample(7, BTN_DPAD_DOWN, at + repeat, &[]);
            assert_eq!((fresh[0].0, fresh[0].1), (Dir::Down, false));
            assert!(!fresh[0].2.retired());
            let at = at + repeat + first;
            assert!(raw_sample(7, BTN_DPAD_DOWN, at, &[])[0].1);
            assert!(raw_sample(7, BTN_DPAD_DOWN, at + repeat, &[Press::B]).is_empty());
            assert!(raw_sample(7, BTN_DPAD_DOWN, at + repeat + first, &[]).is_empty());
        }
    }

    #[test]
    fn controller_levels_keep_their_order() {
        let (slow, normal, fast) = (repeat_times(0), repeat_times(1), repeat_times(2));
        assert!(slow.1 > normal.1 && normal.1 > fast.1);
        assert!(slow.0 > normal.0 && normal.0 > fast.0);
        for raw in 0..=u8::MAX {
            let tier = if raw <= 2 { raw } else { 1 };
            assert_eq!(effective_repeat_level(raw), tier);
            assert_eq!(repeat_times(raw), match tier {
                0 => (Duration::from_millis(480), Duration::from_millis(180)),
                2 => (Duration::from_millis(260), Duration::from_millis(68)),
                _ => (Duration::from_millis(350), Duration::from_millis(110)),
            });
        }
        for level in 0..3 {
            let (on, off) = stick_edges(level);
            assert!(on > off && off > 0.0 && on < 1.0, "the stick needs a gap between on and off");
        }
        assert!(stick_edges(0).0 > stick_edges(1).0 && stick_edges(1).0 > stick_edges(2).0);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn a_dpad_tap_supersedes_a_drifting_stick_even_on_the_same_axis() {
        let mut held = HashMap::<u32, HeldDirections>::new();
        let (first, repeat) = repeat_times(1);
        let mut step = |now, buttons, lx| {
            let mut nav = Navigation::default();
            let mut sample = client::LauncherPadSample { id: 7, buttons, lx, ..Default::default() };
            let pad = held.entry(7).or_default();
            pad.suppress_held(&mut sample);
            nav.update(pad, &sample, &mut Vec::new());
            nav.resolve(&mut held, &[]);
            held.get_mut(&7).unwrap().due(now, first, repeat).collect::<Vec<_>>()
        };
        let now = Instant::now();
        assert_eq!(step(now, 0, 0.90), [Dir::Right]);
        assert_eq!(step(now + repeat, BTN_DPAD_RIGHT, 0.90), [Dir::Right]);
        assert!(step(now + first, 0, 0.90).is_empty());
        assert!(step(now + first * 2, 0, 0.90).is_empty());
        assert!(step(now + first * 3, 0, 0.0).is_empty());
        assert_eq!(step(now + first * 4, 0, -0.90), [Dir::Left]);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn a_new_pad_retires_only_the_old_move_and_keeps_the_other_buttons() {
        for reverse in [false, true] {
            let mut held = HashMap::<u32, HeldDirections>::new();
            let (first, repeat) = repeat_times(1);
            let mut step = |now, left, right| {
                let mut nav = Navigation::default();
                let mut events = Vec::new();
                let mut pads = [(1, left), (2, right)];
                if reverse {
                    pads.reverse();
                }
                for (id, buttons) in pads {
                    let mut sample = client::LauncherPadSample { id, buttons, ..Default::default() };
                    let pad = held.entry(id).or_default();
                    pad.suppress_held(&mut sample);
                    nav.update(pad, &sample, &mut events);
                }
                nav.resolve(&mut held, &[]);
                for pad in held.values_mut() {
                    events.extend(pad.due(now, first, repeat).map(Press::Move));
                }
                events
            };
            let now = Instant::now();
            assert_eq!(step(now, BTN_DPAD_LEFT, 0), [Press::Move(Dir::Left)]);
            assert_eq!(step(now + repeat, BTN_DPAD_LEFT | BTN_DPAD_UP, 0), [Press::Move(Dir::Up)]);
            assert_eq!(step(now + first, BTN_DPAD_LEFT, BTN_DPAD_RIGHT), [Press::Move(Dir::Right)]);
            assert!(step(now + first + repeat, BTN_DPAD_LEFT, 0).is_empty());
            assert_eq!(step(now + first * 2, BTN_DPAD_LEFT | BTN_Y, 0), [Press::Y]);
            assert!(step(now + first * 3, 0, 0).is_empty());
            assert_eq!(step(now + first * 4, BTN_DPAD_LEFT, 0), [Press::Move(Dir::Left)]);
        }
    }

    // Observe the channel between the reader and ROOT, not the internal Press
    // used by the repeat calculation. These fixtures have no FPS target.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[derive(Debug, PartialEq)]
    enum ReaderEdge {
        Connected(usize),
        FreshMove(u32, Dir),
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn reader_edges(rx: mpsc::Receiver<PadEvent>) -> Vec<ReaderEdge> {
        rx.try_iter()
            .map(|event| match event {
                PadEvent::Connected(n) => ReaderEdge::Connected(n),
                PadEvent::NavigationMove { source, dir, repeated: false, fps: None, .. } => {
                    ReaderEdge::FreshMove(source, dir)
                }
                PadEvent::NavigationMove { source, dir, repeated, fps, .. } => panic!(
                    "unexpected navigation: source={source} dir={dir:?} repeated={repeated} fps={}",
                    fps.is_some()
                ),
                other => panic!("unexpected reader event: {:?}", std::mem::discriminant(&other)),
            })
            .collect()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn queued_taps_are_not_swallowed_without_a_resume_monitor() {
        let (send, frames) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        for buttons in [0, BTN_DPAD_RIGHT, 0, BTN_DPAD_RIGHT, 0] {
            let pad = client::LauncherPadSample { id: 7, buttons, ..Default::default() };
            let frame = LauncherPadFrame { connected: 1, pads: vec![pad] };
            send.send((InputStamp::default(), frame)).unwrap();
        }
        drop(send);
        read_pads(frames, tx, egui::Context::default());
        use ReaderEdge::{Connected, FreshMove};
        assert_eq!(reader_edges(rx), [
            Connected(1), FreshMove(7, Dir::Right), FreshMove(7, Dir::Right), Connected(0),
        ]);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn opening_a_menu_or_confirming_cancels_the_previous_repeat_deadline() {
        let now = Instant::now();
        let (first, repeat) = repeat_times(1);
        for action in [Press::A, Press::B, Press::Guide, Press::Start, Press::QuickAccess, Press::ToggleOsk] {
            let mut held = HashMap::<u32, HeldDirections>::new();
            let pad = held.entry(7).or_default();
            let raw = client::LauncherPadSample { id: 7, ly: -0.9, ry: 0.9, ..Default::default() };
            let mut sample = raw;
            pad.suppress_held(&mut sample);
            pad.update_sample(&sample, &mut Vec::new());
            assert_eq!(pad.due(now, first, repeat).next(), Some(Dir::Down));
            assert_eq!(pad.due_scroll(now), Some(-1));
            Navigation::default().resolve(&mut held, &[action]);
            assert_eq!(next_repeat(&held, now), None);
            let pad = held.get_mut(&7).unwrap();
            let mut sample = raw;
            sample.buttons = BTN_Y;
            pad.suppress_held(&mut sample);
            let mut out = Vec::new();
            pad.update_sample(&sample, &mut out);
            assert_eq!(out, [Press::Y]);
            assert_eq!(pad.due(now + first, first, repeat).next(), None);
            assert_eq!(pad.due_scroll(now + first), None);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn simultaneous_confirmation_retires_fresh_moves_until_neutral() {
        let mut held = HashMap::<u32, HeldDirections>::new();
        let now = Instant::now();
        let (first, repeat) = repeat_times(1);
        let mut step = |buttons, ry| {
            let mut sample = client::LauncherPadSample { id: 2, buttons, ry, ..Default::default() };
            let pad = held.entry(2).or_default();
            let mut navigation = Navigation::default();
            let mut events = Vec::new();
            pad.suppress_held(&mut sample);
            navigation.update(pad, &sample, &mut events);
            navigation.resolve(&mut held, &events);
            let pad = held.get_mut(&2).unwrap();
            let direction = pad.due(now, first, repeat).next();
            (events, direction, pad.due_scroll(now))
        };
        let button = if SWAP_AB.load(Ordering::Relaxed) { BTN_B } else { BTN_A };
        assert_eq!(step(button | BTN_DPAD_UP, -0.8), (vec![Press::A], None, None));
        assert_eq!(step(BTN_DPAD_UP, -0.8), (vec![], None, None));
        assert_eq!(step(0, 0.0), (vec![], None, None));
        assert_eq!(step(BTN_DPAD_UP, -0.8), (vec![], Some(Dir::Up), Some(1)));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn a_short_reverse_scroll_is_immediate_and_retires_the_other_scroll() {
        let mut held = HashMap::<u32, HeldDirections>::new();
        let mut step = |now, a, b| {
            let mut nav = Navigation::default();
            for (id, ry) in [(7, a), (8, b)] {
                let mut sample = client::LauncherPadSample { id, ry, ..Default::default() };
                let pad = held.entry(id).or_default();
                pad.suppress_held(&mut sample);
                nav.update(pad, &sample, &mut Vec::new());
            }
            nav.resolve(&mut held, &[]);
            held.values_mut().filter_map(|pad| pad.due_scroll(now)).collect::<Vec<_>>()
        };
        let now = Instant::now();
        assert_eq!(step(now, -0.9, 0.0), [1]);
        assert_eq!(step(now + Duration::from_millis(10), 0.9, 0.0), [-1]);
        assert_eq!(step(now + SCROLL_REPEAT * 2, 0.9, -0.9), [1]);
        assert!(step(now + SCROLL_REPEAT * 3, 0.9, 0.0).is_empty());
        assert_eq!(next_repeat(&held, now), None);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn same_count_replacement_needs_neutral_and_never_steals_background_focus() {
        for focused in [true, false] {
            let ctx = egui::Context::default();
            let (input, _publisher) = Input::test_pair();
            let focus = PadFocus::default();
            focus.set(focused);
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::NULL, input.clone());
                d.insert_temp(egui::Id::NULL, focus);
            });
            let (send, frames) = mpsc::channel();
            let (tx, rx) = mpsc::channel();
            let sample = |id, buttons, lx| client::LauncherPadSample { id, buttons, lx, ..Default::default() };
            let drifting = sample(21, 0, 0.9);
            let mut replacement = sample(23, BTN_DPAD_DOWN | BTN_A | BTN_GUIDE, 0.0);
            replacement.touchpads[0].down = true;
            replacement.touchpads[0].click = true;
            for pads in [
                vec![sample(21, 0, 0.0), sample(22, 0, 0.0)],
                vec![drifting, sample(22, 0, 0.0)],
                vec![sample(22, BTN_DPAD_DOWN, 0.0), drifting],
                vec![drifting, replacement],
                // A held contact/click and chord aren't new edges on the replacement.
                vec![replacement, drifting],
                // Releasing Guide/A and touch does not rearm the still-held Down.
                vec![drifting, sample(23, BTN_DPAD_DOWN, 0.0)],
                vec![sample(23, 0, 0.0), drifting],
                vec![sample(23, BTN_DPAD_DOWN, 0.0), drifting],
                vec![drifting, sample(23, 0, 0.0)],
                vec![sample(23, BTN_DPAD_UP, 0.0), drifting],
                vec![drifting],
                vec![],
            ] {
                send.send((input.stamp(), LauncherPadFrame { connected: pads.len(), pads })).unwrap();
            }
            drop(send);
            read_pads(frames, tx, ctx);
            use ReaderEdge::{Connected, FreshMove};
            let edges = reader_edges(rx);
            if focused {
                assert_eq!(edges, [
                    Connected(2), FreshMove(21, Dir::Right), FreshMove(22, Dir::Down),
                    FreshMove(23, Dir::Down), FreshMove(23, Dir::Up), Connected(1), Connected(0),
                ]);
            } else {
                assert_eq!(edges, [Connected(2), Connected(1), Connected(0)]);
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn stick_diagonal_tracks_one_axis_without_repeating_on_minor_jitter() {
        let now = Instant::now();
        let (first, repeat) = repeat_times(1);
        let mut pad = HeldDirections::default();
        let mut step = |ms, lx, ly| {
            let sample = client::LauncherPadSample { lx, ly, ..Default::default() };
            Navigation::default().update(&mut pad, &sample, &mut Vec::new());
            pad.due(now + Duration::from_millis(ms), first, repeat).collect::<Vec<_>>()
        };
        assert_eq!(step(0, 0.75, 0.96), [Dir::Up]);
        assert!(step(10, 0.81, 0.79).is_empty());
        assert!(step(20, 0.79, 0.81).is_empty());
        assert_eq!(step(30, 1.0, 0.74), [Dir::Right]);
        assert!(step(40, 0.80, 0.82).is_empty());
        assert_eq!(step(410, 0.82, 0.80), [Dir::Right]);
        assert!(step(420, 0.0, 0.0).is_empty());
        assert_eq!(pad.next_deadline(), None);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn rolling_a_held_stick_across_a_focus_boundary_cannot_leak_the_other_axis() {
        let raw = client::LauncherPadSample { lx: 0.93, ..Default::default() };
        let mut state = HeldDirections::baseline(raw);
        for (lx, ly) in [(0.8, 0.8), (0.05, 0.96), (0.0, 0.88)] {
            let mut sample = client::LauncherPadSample { lx, ly, buttons: BTN_Y, ..Default::default() };
            state.suppress_held(&mut sample);
            assert_eq!(sample.buttons, BTN_Y);
            assert_eq!((sample.lx, sample.ly), (0.0, 0.0));
        }
        state.suppress_held(&mut client::LauncherPadSample::default());
        let mut fresh = client::LauncherPadSample { ly: 0.8, ..Default::default() };
        state.suppress_held(&mut fresh);
        assert_eq!(fresh.ly, 0.8);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn inventory_refresh_follows_connection_ids_even_when_count_is_unchanged() {
        for (ids, expected) in [
            (vec![vec![1, 2], vec![2, 1]], false),
            (vec![vec![1, 2], vec![1, 3]], true),
            (vec![vec![1], vec![], vec![1]], true),
        ] {
            let ctx = egui::Context::default();
            let focus = PadFocus::default();
            ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, focus.clone()));
            let (send, frames) = mpsc::channel();
            let (tx, _rx) = mpsc::channel();
            for row in ids {
                let connected = row.len();
                let pads = row.into_iter().map(|id| client::LauncherPadSample { id, ..Default::default() }).collect();
                send.send((InputStamp::default(), LauncherPadFrame { connected, pads })).unwrap();
            }
            drop(send);
            read_pads(frames, tx, ctx);
            assert_eq!(focus.take_inventory_change(), expected);
            assert!(!focus.take_inventory_change());
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn rolling_dpad_wins_over_a_due_repeat_until_the_old_direction_releases() {
        let now = Instant::now();
        let (first, repeat) = repeat_times(1);
        let mut pad = HeldDirections::default();
        let mut step = |time, buttons| {
            let mut sample = client::LauncherPadSample { buttons, ..Default::default() };
            pad.suppress_held(&mut sample);
            Navigation::default().update(&mut pad, &sample, &mut Vec::new());
            pad.due(time, first, repeat).collect::<Vec<_>>()
        };
        assert_eq!(step(now, BTN_DPAD_LEFT), [Dir::Left]);
        assert_eq!(step(now + first, BTN_DPAD_LEFT | BTN_DPAD_UP), [Dir::Up]);
        assert!(step(now + first + repeat, BTN_DPAD_LEFT).is_empty());
        assert!(step(now + first * 2, 0).is_empty());
        assert_eq!(step(now + first * 3, BTN_DPAD_LEFT), [Dir::Left]);
    }

    #[test]
    fn short_tap_fires_and_release_cancels_repeat() {
        let mut held = HeldDirections::default();
        let now = Instant::now();
        let (first, repeat) = repeat_times(1);
        held.dpad[2] = true;
        assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Left]);
        held.dpad[2] = false;
        assert!(held.due(now + first, first, repeat).next().is_none());
        held.dpad[2] = true;
        assert_eq!(held.due(now + first, first, repeat).collect::<Vec<_>>(), [Dir::Left]);
        assert_eq!(held.due(now + first + first, first, repeat).collect::<Vec<_>>(), [Dir::Left]);
    }

    #[test]
    fn backspace_never_goes_back() {
        for typing in [false, true] {
            let map = key_map(typing);
            assert!(!map.iter().any(|(k, _)| *k == Key::Backspace), "Backspace mapped (typing: {typing})");
            assert!(map.iter().any(|(k, p)| *k == Key::Escape && *p == Press::B), "Esc must be back (typing: {typing})");
        }
    }

    #[test]
    fn typing_keeps_letters_for_the_text_box() {
        let map = key_map(true);
        for key in [Key::Space, Key::Q, Key::E, Key::X, Key::Y, Key::M, Key::W, Key::A, Key::S, Key::D] {
            assert!(!map.iter().any(|(k, _)| *k == key), "{key:?} must type, not act");
        }
    }

    #[test]
    fn launcher_guide_x_keeps_chords_out_of_plain_menu_input() {
        let run = |samples: &[u16]| {
            let mut pad = HeldDirections::default();
            let mut out = Vec::new();
            for &buttons in samples {
                pad.update_sample_with_swap(
                    &client::LauncherPadSample { id: 1, buttons, ..Default::default() },
                    &mut out,
                    false,
                );
            }
            out
        };
        assert_eq!(run(&[BTN_GUIDE, 0]), [Press::Guide]);
        assert_eq!(run(&[BTN_B, 0]), [Press::B]);
        assert_eq!(run(&[BTN_X, 0]), [Press::X]);

        let both = BTN_GUIDE | BTN_X;
        for samples in [
            [BTN_GUIDE, both, BTN_X, 0],
            [BTN_GUIDE, both, BTN_GUIDE, 0],
            [both, both, BTN_X, 0],
            [both, both, BTN_GUIDE, 0],
            [both, both, both, 0],
        ] {
            assert_eq!(run(&samples), [Press::ToggleOsk]);
        }
        // The same physical chord can arrive with X one sample earlier.
        assert_eq!(run(&[BTN_X, both, BTN_GUIDE, 0]), [Press::ToggleOsk]);
        assert_eq!(run(&[BTN_X, both, BTN_X, 0, BTN_GUIDE, 0]), [Press::ToggleOsk, Press::Guide]);
        // No overlap: two independent actions remain independent.
        assert_eq!(run(&[BTN_X, 0, BTN_GUIDE, 0]), [Press::X, Press::Guide]);
    }

    #[test]
    fn w37_background_retains_only_system_shortcuts() {
        let sample = [Press::A, Press::B, Press::Guide, Press::QuickAccess, Press::ToggleOsk,
            Press::Screenshot, Press::SaveClip, Press::Move(Dir::Up)];
        assert_eq!(sample.into_iter().filter(|p| is_background_hotkey(*p)).collect::<Vec<_>>(),
            [Press::Guide, Press::QuickAccess, Press::ToggleOsk, Press::Screenshot, Press::SaveClip]);
    }

    #[test]
    fn w52_quick_access_alias_rollover_releases_jointly_and_never_opens_guide() {
        let run = |swap: bool, samples: &[(u16, bool)]| {
            let mut pad = HeldDirections::default();
            let mut out = Vec::new();
            for &(buttons, misc) in samples {
                pad.update_sample_with_swap(
                    &client::LauncherPadSample { id: 1, buttons, misc, ..Default::default() },
                    &mut out, swap);
            }
            out
        };
        for swap in [false, true] {
            let confirm = if swap { BTN_B } else { BTN_A };
            let chord = BTN_GUIDE | confirm;
            for samples in [
                [(BTN_GUIDE,false), (BTN_GUIDE,true), (BTN_GUIDE,false), (0,false)],
                [(0,true), (BTN_GUIDE,true), (chord,false), (0,false)],
                [(chord,false), (0,true), (chord,true), (0,false)],
                [(chord,false), (confirm,false), (chord,false), (0,false)],
                [(BTN_GUIDE,false), (0,true), (0,true), (0,false)],
                [(0,true), (confirm,false), (chord,true), (0,false)],
            ] {
                let mut sequence = samples.to_vec();
                sequence.extend([(BTN_GUIDE,false),(0,false),(0,true),(0,false)]);
                assert_eq!(run(swap,&sequence),
                    [Press::QuickAccess,Press::Guide,Press::QuickAccess], "{swap}: {samples:?}");
            }
            // Misc and an otherwise plain confirm in the same sample
            // cannot also press through to the newly opened menu.
            assert_eq!(run(swap,&[(confirm,true),(confirm,false),(0,false),
                (confirm,false),(0,false)]),[Press::QuickAccess,Press::A]);
        }
    }

    #[test]
    fn m26g_exchanged_quick_partner_stays_owned_until_joint_neutral() {
        for old_swap in [false, true] {
            let old_partner = if old_swap { BTN_B } else { BTN_A };
            let new_swap = !old_swap;
            let mut pad = HeldDirections::default();
            let mut peer = HeldDirections::default();
            let mut out = Vec::new();
            let raw = |id, buttons, misc| client::LauncherPadSample { id, buttons, misc, ..Default::default() };
            pad.update_sample_with_swap(&raw(1, BTN_GUIDE | old_partner, false), &mut out, old_swap);
            assert_eq!(out, [Press::QuickAccess]);
            // Guide was released, but the physical partner stays down during
            // exchange. It can roll back into Guide+partner / Misc without
            // opening a second standalone menu on Guide release.
            for (buttons, misc) in [(old_partner,false),(old_partner|BTN_GUIDE,false),
                (old_partner,false),(old_partner,true),(old_partner,false)] {
                pad.update_sample_with_swap(&raw(1,buttons,misc), &mut out, new_swap);
                assert_eq!(out, [Press::QuickAccess]);
                assert!(pad.quick_latched.active());
            }
            // Another physical pad's independently released Guide is valid.
            peer.update_sample_with_swap(&raw(2,BTN_GUIDE,false),&mut out,new_swap);
            peer.update_sample_with_swap(&raw(2,0,false),&mut out,new_swap);
            assert_eq!(out,[Press::QuickAccess,Press::Guide]);
            pad.update_sample_with_swap(&raw(1,0,false),&mut out,new_swap);
            assert!(!pad.quick_latched.active());
            pad.update_sample_with_swap(&raw(1,BTN_GUIDE,false),&mut out,new_swap);
            pad.update_sample_with_swap(&raw(1,0,false),&mut out,new_swap);
            assert_eq!(out,[Press::QuickAccess,Press::Guide,Press::Guide]);
        }
    }

    #[test]
    fn m26g_quick_alias_policy_retains_old_partner_across_exchange_and_rebaseline() {
        let mut alias = QuickAlias::default();
        alias.claim(BTN_B);
        alias.retain_until_neutral(BTN_A, BTN_B, false);
        assert!(alias.active());
        assert_eq!(alias.mask(BTN_A), BTN_A | BTN_B);
        // Simulate a scope retirement carrying exactly the owned old mask.
        let mut blocked = QuickAlias::default();
        blocked.claim(alias.partners);
        blocked.retain_until_neutral(BTN_A, BTN_B | BTN_GUIDE, false);
        blocked.retain_until_neutral(BTN_A, BTN_B, false);
        assert!(blocked.active());
        blocked.retain_until_neutral(BTN_A, 0, true);
        assert!(blocked.active());
        blocked.retain_until_neutral(BTN_A, 0, false);
        assert!(!blocked.active());
        assert_eq!(blocked.mask(BTN_A), BTN_A);
    }

    #[test]
    fn w52_misc_alias_cancels_existing_confirm_hold_and_does_not_replay_it() {
        let now = Instant::now();
        let mut hold = ConfirmHold::default();
        let down = client::LauncherPadSample { id:7, buttons:BTN_A, ..Default::default() };
        let aliased = client::LauncherPadSample {misc:true,..down};
        let up = client::LauncherPadSample {buttons:0,..down};
        assert!(matches!(hold.update(&[down],BTN_A,&mut vec![Press::A],now),
            Some(PadEvent::ConfirmDown(true,Some(_),_))));
        assert!(matches!(hold.update(&[aliased],BTN_A,&mut vec![Press::QuickAccess],now),
            Some(PadEvent::ConfirmDown(false,None,_))));
        assert!(hold.update(&[down],BTN_A,&mut vec![Press::A],now).is_none());
        assert!(hold.update(&[up],BTN_A,&mut vec![],now).is_none());
        assert!(matches!(hold.update(&[down],BTN_A,&mut vec![Press::A],now),
            Some(PadEvent::ConfirmDown(true,Some(_),_))));
        // If the release and dedicated QAM edge share a sample, no old tap.
        assert!(matches!(hold.update(&[client::LauncherPadSample{misc:true,..up}],BTN_A,
            &mut vec![Press::QuickAccess],now),Some(PadEvent::ConfirmDown(false,None,_))));
    }

    #[test]
    fn w52_guide_b_aborted_or_competing_hold_never_falls_through_or_replays() {
        let raw = |buttons| client::LauncherPadSample {id:1,buttons,..Default::default()};
        for first_release in [BTN_GUIDE, BTN_B, 0] {
            let mut pad = HeldDirections::default();
            let mut out = Vec::new();
            pad.update_sample_with_swap(&raw(BTN_GUIDE | BTN_B),&mut out,false);
            let deadline = pad.guide_b_deadline.unwrap();
            pad.update_sample_with_swap(&raw(first_release),&mut out,false);
            pad.update_sample_with_swap(&raw(0),&mut out,false);
            assert!(out.is_empty());
            assert!(pad.due_chords(deadline + Duration::from_secs(1)).is_empty());
            pad.update_sample_with_swap(&raw(BTN_GUIDE),&mut out,false);
            pad.update_sample_with_swap(&raw(0),&mut out,false);
            assert_eq!(out,[Press::Guide]);
        }
        for initial in [BTN_B, BTN_X] {
            let mut pad = HeldDirections::default();
            let mut out = Vec::new();
            pad.update_sample_with_swap(&raw(BTN_GUIDE|initial),&mut out,false);
            let due = pad.guide_b_deadline.unwrap_or_else(Instant::now) + Duration::from_secs(2);
            pad.update_sample_with_swap(&raw(BTN_GUIDE|BTN_B|BTN_X),&mut out,false);
            assert_eq!(out,[Press::ToggleOsk]);
            assert!(pad.due_chords(due).is_empty());
            pad.update_sample_with_swap(&raw(0),&mut out,false);
            assert_eq!(out,[Press::ToggleOsk]);
            pad.update_sample_with_swap(&raw(BTN_GUIDE|BTN_B),&mut out,false);
            let fresh = pad.guide_b_deadline.unwrap();
            assert_eq!(pad.due_chords(fresh),[Press::ForceQuitPrompt]);
            assert!(pad.due_chords(fresh + Duration::from_secs(1)).is_empty());
            pad.update_sample_with_swap(&raw(0),&mut out,false);
            assert_eq!(out,[Press::ToggleOsk]);
        }
        let mut pad = HeldDirections::default();
        let mut out = Vec::new();
        pad.update_sample_with_swap(&raw(BTN_GUIDE|BTN_B),&mut out,false);
        let deadline = pad.guide_b_deadline.unwrap();
        pad.update_sample_with_swap(&raw(BTN_GUIDE|BTN_B),&mut out,true);
        assert!(pad.due_chords(deadline+Duration::from_secs(1)).is_empty());
        pad.update_sample_with_swap(&raw(0),&mut out,true);
        assert!(out.is_empty());
    }

    #[test]
    fn guide_chord_emits_quick_access_without_guide_or_a() {
        SWAP_AB.store(false, Ordering::Relaxed);
        let mut held = HeldDirections::default();
        let mut out = Vec::new();
        // Standalone Guide emits on release.
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() }, &mut out);
        assert!(out.is_empty());
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() }, &mut out);
        assert_eq!(out, [Press::Guide]);
        out.clear();

        // Guide + A emits QuickAccess immediately and suppresses Guide on release.
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() }, &mut out);
        assert!(out.is_empty());
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | BTN_A, ..Default::default() }, &mut out);
        assert_eq!(out, [Press::QuickAccess]);
        out.clear();
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() }, &mut out);
        assert!(out.is_empty());
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() }, &mut out);
        assert!(out.is_empty());

        // Guide + X emits ToggleOsk immediately and suppresses Guide on release.
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() }, &mut out);
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | BTN_X, ..Default::default() }, &mut out);
        assert_eq!(out, [Press::ToggleOsk]);
        out.clear();
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() }, &mut out);
        assert!(out.is_empty());

        // Dedicated Quick Access button (`misc`) emits QuickAccess on rising edge only.
        held.update_sample(&client::LauncherPadSample { id: 1, misc: true, ..Default::default() }, &mut out);
        held.update_sample(&client::LauncherPadSample { id: 1, misc: true, ..Default::default() }, &mut out);
        assert_eq!(out, [Press::QuickAccess]);
        out.clear();

        // L3 / R3 emit cleanly.
        held.update_sample(&client::LauncherPadSample { id: 1, buttons: BTN_LSTICK | BTN_RSTICK, ..Default::default() }, &mut out);
        assert_eq!(out, [Press::L3, Press::R3]);
    }

    #[test]
    fn right_stick_scrolls_and_triggers_fire_once() {
        let mut held = HeldDirections::default();
        let mut out = Vec::new();
        let now = Instant::now();
        held.update_sample(&client::LauncherPadSample { id: 1, ry: -0.8, ..Default::default() }, &mut out);
        assert_eq!(held.due_scroll(now), Some(1));
        assert_eq!(held.due_scroll(now + Duration::from_millis(20)), None);
        assert_eq!(held.due_scroll(now + SCROLL_REPEAT), Some(1));
        held.update_sample(&client::LauncherPadSample { id: 1, ry: 0.0, ..Default::default() }, &mut out);
        assert_eq!(held.due_scroll(now + SCROLL_REPEAT * 2), None);

        out.clear();
        held.update_sample(&client::LauncherPadSample { id: 1, lt: 0.50, ..Default::default() }, &mut out);
        assert_eq!(out, [Press::Lt]);
        out.clear();
        held.update_sample(&client::LauncherPadSample { id: 1, lt: 0.9, ..Default::default() }, &mut out);
        assert!(out.is_empty());
        held.update_sample(&client::LauncherPadSample { id: 1, lt: 0.1, ..Default::default() }, &mut out);
        assert!(out.is_empty());
        held.update_sample(&client::LauncherPadSample { id: 1, lt: 0.50, ..Default::default() }, &mut out);
        assert_eq!(out, [Press::Lt]);
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn resume_requires_release_per_control_without_blocking_back() {
        let mut sample = client::LauncherPadSample {
            buttons: BTN_GUIDE | BTN_A | BTN_DPAD_UP,
            misc: true, lx: 0.9, ry: -0.7, lt: 0.6, rt: 0.8, ..Default::default()
        };
        sample.touchpads[0].down = true;
        let mut pad = HeldDirections { blocked: sample, ..Default::default() };
        let mut out = Vec::new();
        let mut held = sample;
        pad.suppress_held(&mut held);
        pad.update_sample(&held, &mut out);
        assert_eq!(held, client::LauncherPadSample::default());
        assert!(out.is_empty());
        assert!(!pad.guide_down);
        assert_eq!(pad.next_deadline(), None);
        let mut back = sample;
        back.buttons |= BTN_B;
        pad.suppress_held(&mut back);
        pad.update_sample(&back, &mut out);
        assert_eq!(out, [Press::B]);
        out.clear();
        let mut neutral = client::LauncherPadSample::default();
        pad.suppress_held(&mut neutral);
        pad.update_sample(&neutral, &mut out);
        assert!(out.is_empty());
        let mut fresh = sample;
        pad.suppress_held(&mut fresh);
        assert_eq!(fresh, sample);
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn changes_only_preserve_first_tap_but_reconnected_pads_need_a_baseline() {
        use crate::odin_resume::Action;
        for reconnect in [None, Some(1), Some(2)] {
            let ctx = egui::Context::default();
            let (input, publish) = Input::test_pair();
            ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, input.clone()));
            let (send, frames) = mpsc::channel();
            let (tx, rx) = mpsc::channel();
            let sample = |id, buttons| LauncherPadFrame {
                connected: 1,
                pads: vec![client::LauncherPadSample { id, buttons, ..Default::default() }],
            };
            let before = if reconnect.is_some() { BTN_A } else { 0 };
            send.send((input.stamp(), sample(1, before))).unwrap();
            publish(Action::PrepareForSleep);
            if reconnect.is_some() {
                send.send((input.stamp(), LauncherPadFrame::default())).unwrap();
            }
            publish(Action::Resume);
            let id = reconnect.unwrap_or(1);
            send.send((input.stamp(), sample(id, BTN_A))).unwrap();
            send.send((input.stamp(), sample(id, 0))).unwrap();
            if reconnect.is_some() {
                send.send((input.stamp(), sample(id, BTN_A))).unwrap();
            }
            drop(send);
            read_pads(frames, tx, ctx);
            let presses: Vec<_> = rx.try_iter().filter_map(|e| match e {
                PadEvent::Press(p) => Some(p),
                _ => None,
            }).collect();
            assert_eq!(presses, [Press::A]);
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn w52_resume_output_pending_sample_never_replays_held_chord_trigger_or_touch() {
        use crate::odin_resume::Action;
        let ctx = egui::Context::default();
        let (input, publish) = Input::test_pair();
        ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, input.clone()));
        Input::install_output_gate(&ctx);
        let gate = Input::output_gate(&ctx).unwrap();
        let (send, frames) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let frame = |pad| LauncherPadFrame { connected: 1, pads: vec![pad] };
        let mut held_pad = client::LauncherPadSample {
            id: 1, buttons: BTN_GUIDE | BTN_B, lt: 0.9, rt: 0.8, ..Default::default()
        };
        held_pad.touchpads[0].down = true;
        held_pad.touchpads[1].down = true;
        send.send((gate.capture(&input), frame(held_pad))).unwrap();
        // Two fast wakes overtake the reader; the old id is no witness for
        // the replacement and the first held frame was captured pre-ready.
        for _ in 0..2 {
            publish(Action::PrepareForSleep);
            publish(Action::Resume);
        }
        Input::output_cleanup(&ctx, input.stamp());
        let pre_ready = gate.capture(&input);
        assert!(!gate.permits(input.stamp()));
        held_pad.id = 2;
        Input::output_witness(&ctx, input.stamp(), true, false);
        let ready = gate.capture(&input);
        assert_ne!(pre_ready, ready);
        // Consume the captured pre-ready frame only after readiness opened.
        send.send((pre_ready, frame(held_pad))).unwrap();
        send.send((ready, frame(held_pad))).unwrap();
        send.send((ready, frame(client::LauncherPadSample { id: 2, ..Default::default() }))).unwrap();
        send.send((ready, frame(client::LauncherPadSample { id: 2, buttons: BTN_B, ..Default::default() }))).unwrap();
        send.send((ready, frame(client::LauncherPadSample { id: 2, ..Default::default() }))).unwrap();
        drop(send);
        read_pads(frames, tx, ctx);
        let presses: Vec<_> = rx.try_iter().filter_map(|e| match e {
            PadEvent::Press(p) => Some(p),
            _ => None,
        }).collect();
        assert_eq!(presses, [Press::B]);
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn w52_resume_output_ready_first_real_edge_survives_missing_intermediate_read() {
        use crate::odin_resume::Action;
        for id in [1, 2] {
            let ctx = egui::Context::default();
            let (input, publish) = Input::test_pair();
            ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, input.clone()));
            Input::install_output_gate(&ctx);
            let gate = Input::output_gate(&ctx).unwrap();
            let (send, frames) = mpsc::channel();
            let (tx, rx) = mpsc::channel();
            let frame = |id, buttons| LauncherPadFrame {
                connected: 1, pads: vec![client::LauncherPadSample { id, buttons, ..Default::default() }],
            };
            send.send((gate.capture(&input), frame(1, 0))).unwrap();
            publish(Action::PrepareForSleep);
            publish(Action::Resume);
            Input::output_cleanup(&ctx, input.stamp());
            Input::output_witness(&ctx, input.stamp(), true, false);
            let ready = gate.capture(&input);
            send.send((ready, frame(id, BTN_B))).unwrap();
            send.send((ready, frame(id, 0))).unwrap();
            if id != 1 {
                // Unknown physical source requires one baseline/release,
                // then its very first real new press is admitted.
                send.send((ready, frame(id, BTN_B))).unwrap();
                send.send((ready, frame(id, 0))).unwrap();
            }
            drop(send);
            read_pads(frames, tx, ctx);
            let presses: Vec<_> = rx.try_iter().filter_map(|e| match e {
                PadEvent::Press(p) => Some(p),
                _ => None,
            }).collect();
            assert_eq!(presses, [Press::B]);
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn invalid_guide_cannot_become_a_bare_confirm_or_x() {
        for chord in [BTN_A, BTN_X] {
            for guide in [BTN_GUIDE, 0] {
                let raw = |buttons| client::LauncherPadSample { buttons, ..Default::default() };
                let mut pad = HeldDirections::baseline(raw(BTN_GUIDE));
                for (buttons, expected) in [(guide | chord, 0), (chord, 0), (0, 0), (chord, chord)] {
                    let mut sample = raw(buttons);
                    pad.suppress_held(&mut sample);
                    assert_eq!(sample.buttons, expected);
                }
            }
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn reconnected_face_then_guide_needs_release_but_fresh_chords_still_work() {
        let run = |face, second| {
            let raw = |buttons| client::LauncherPadSample { buttons, ..Default::default() };
            let mut state = HeldDirections::baseline(raw(face));
            let mut out = Vec::new();
            for buttons in [face, second, 0, BTN_GUIDE, 0] {
                let mut sample = raw(buttons);
                state.suppress_held(&mut sample);
                state.update_sample(&sample, &mut out);
            }
            out
        };
        for face in [BTN_A, BTN_X] {
            assert_eq!(run(face, face | BTN_GUIDE), [Press::Guide]);
            assert_eq!(run(face, BTN_GUIDE), [Press::Guide, Press::Guide]);
        }
        let both = BTN_A | BTN_X | BTN_GUIDE;
        assert_eq!(run(BTN_A, both), [Press::ToggleOsk, Press::Guide]);
        assert_eq!(run(BTN_X, both), [Press::QuickAccess, Press::Guide]);
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn w52_rejoined_magnifier_waits_for_joint_neutral_then_restores_guide() {
        let pair = BTN_GUIDE | BTN_LB;
        let raw = |buttons| client::LauncherPadSample { id: 7, buttons, ..Default::default() };
        let step = |pad: &mut HeldDirections, buttons| {
            let mut sample = raw(buttons);
            let mut out = Vec::new();
            pad.suppress_held(&mut sample);
            Navigation::default().update(pad, &sample, &mut out);
            out
        };
        for first in [BTN_LB, BTN_GUIDE, pair] {
            for tail in [BTN_LB, BTN_GUIDE] {
                let mut pad = HeldDirections::baseline(raw(first));
                for buttons in [first, pair, tail, pair ^ tail, pair, tail, 0] {
                    assert!(step(&mut pad, buttons).is_empty());
                    assert!(!pad.guide_down && !pad.guide_sheet_shown);
                    assert_eq!(pad.guide_sheet_deadline, None);
                }
                assert!(step(&mut pad, BTN_GUIDE).is_empty());
                assert_eq!(step(&mut pad, 0), [Press::Guide]);
                assert!(step(&mut pad, BTN_GUIDE).is_empty());
                let deadline = pad.guide_sheet_deadline.unwrap();
                assert!(pad.due_chords(deadline).is_empty());
                assert!(pad.guide_sheet_shown);
                assert!(step(&mut pad, 0).is_empty());
                for (buttons, expected) in [(pair, Press::ToggleMagnifier),
                    (BTN_GUIDE | BTN_X, Press::ToggleOsk)] {
                    assert_eq!(step(&mut pad, buttons), [expected]);
                    assert!(step(&mut pad, buttons).is_empty());
                    assert!(step(&mut pad, 0).is_empty());
                }
                let now = Instant::now();
                let mut presses = Vec::new();
                for (buttons, at) in [(BTN_LB, now), (0, now + Duration::from_millis(5))] {
                    let mut sample = raw(buttons);
                    pad.suppress_held(&mut sample);
                    pad.update_sample_with_swap_at(&sample, &mut presses, false, at);
                }
                assert_eq!(presses, [Press::Lb]);
            }
        }
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn w52_reused_pad_id_cannot_fire_or_silence_a_peer_magnifier() {
        for first in [BTN_GUIDE, BTN_LB] {
            let (send, frames) = mpsc::channel();
            let (tx, rx) = mpsc::channel();
            let sample = |id, buttons| client::LauncherPadSample { id, buttons, ..Default::default() };
            let pair = BTN_GUIDE | BTN_LB;
            for (peer, rejoined) in [
                (0, Some(0)), (0, None), (0, Some(first)), (BTN_GUIDE, Some(pair)),
                (pair, Some(first)), (0, Some(pair)), (BTN_LB, Some(pair ^ first)),
                (0, Some(0)), (0, Some(pair)), (0, Some(0)),
            ] {
                let mut pads = vec![sample(1, peer)];
                if let Some(buttons) = rejoined { pads.push(sample(2, buttons)); }
                send.send((InputStamp::default(), LauncherPadFrame { connected: pads.len(), pads })).unwrap();
            }
            drop(send);
            read_pads(frames, tx, egui::Context::default());
            let presses: Vec<_> = rx.try_iter().filter_map(|event| match event {
                PadEvent::Press(press) => Some(press),
                _ => None,
            }).collect();
            assert_eq!(presses, [Press::ToggleMagnifier, Press::Lb, Press::ToggleMagnifier]);
        }
    }

    #[test]
    fn idle_reader_waits_indefinitely_and_only_wakes_for_due_repeats() {
        let mut held = HashMap::new();
        let now = Instant::now();
        assert_eq!(next_repeat(&held, now), None);
        let mut pad = HeldDirections::default();
        pad.next[0] = Some(now + Duration::from_millis(380));
        held.insert(1, pad);
        assert_eq!(next_repeat(&held, now), Some(Duration::from_millis(380)));
        assert_eq!(next_repeat(&held, now + Duration::from_secs(2)), Some(Duration::ZERO));
    }

    #[test]
    fn ab_swap_logic_and_glyph_hints_stay_in_lockstep_and_dedupe_guide_chords() {
        for (swap, confirm_bit, cancel_bit, confirm_glyph, cancel_glyph) in [
            (false, BTN_A, BTN_B, "A", "B"),
            (true, BTN_B, BTN_A, "B", "A"),
        ] {
            // Confirm and Cancel button logic must match on-screen controller hint glyphs in lockstep.
            assert_eq!(button_press(confirm_bit, swap), Some(Press::A));
            assert_eq!(button_press(cancel_bit, swap), Some(Press::B));
            assert_eq!(super::super::glyph_for(Press::A, true, swap), (confirm_glyph, true));
            assert_eq!(super::super::glyph_for(Press::B, true, swap), (cancel_glyph, true));
            assert_eq!(super::super::glyph_for(Press::A, false, swap), ("Enter", false));
            assert_eq!(super::super::glyph_for(Press::B, false, swap), ("Esc", false));

            // Sample-level confirm/cancel translation follows the same swap flag immediately.
            let mut held = HeldDirections::default();
            let mut out = Vec::new();
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: confirm_bit, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: cancel_bit, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() },
                &mut out,
                swap,
            );
            assert_eq!(out, [Press::A, Press::B]);
            out.clear();

            // Repeated confirm or X taps during a single Guide hold emit only one chord and no trailing Guide.
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | confirm_bit, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | confirm_bit, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | BTN_X, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() },
                &mut out,
                swap,
            );
            assert_eq!(out, [Press::QuickAccess]);
        }
    }

    #[test]
    fn guide_rb_chord_emits_screenshot_without_bare_guide_or_rb() {
        let mut held = HeldDirections::default();
        let mut out = Vec::new();
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
            &mut out,
            false,
        );
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | BTN_RB, ..Default::default() },
            &mut out,
            false,
        );
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
            &mut out,
            false,
        );
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() },
            &mut out,
            false,
        );
        assert_eq!(out, [Press::Screenshot]);
    }

    #[test]
    fn guide_select_chord_emits_save_clip_without_bare_guide_or_select() {
        for swap in [false, true] {
            let mut held = HeldDirections::default();
            let mut out = Vec::new();
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | BTN_BACK, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() },
                &mut out,
                swap,
            );
            assert_eq!(out, [Press::SaveClip]);

            // Bare Select without Guide still emits Press::Select.
            out.clear();
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_BACK, ..Default::default() },
                &mut out,
                swap,
            );
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: 0, ..Default::default() },
                &mut out,
                swap,
            );
            assert_eq!(out, [Press::Select]);
        }
    }

    #[test]
    fn directional_long_press_repeat_cadence_and_no_double_trigger() {
        for level in [0u8, 1, 2, 3, 255] {
            let (first, repeat) = repeat_times(level);
            assert!(first > repeat);
            let mut held = HeldDirections::default();
            let mut out = Vec::new();
            let t0 = Instant::now();

            // Press D-pad Down: emits once immediately, never during the initial delay.
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_DPAD_DOWN, ..Default::default() },
                &mut out,
                false,
            );
            assert_eq!(held.due(t0, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
            // Polling again at the exact same instant or inside the initial delay must not double-trigger.
            assert!(held.due(t0, first, repeat).next().is_none());
            assert!(held.due(t0 + first - Duration::from_millis(1), first, repeat).next().is_none());

            // Overlapping left-stick Down while D-pad Down is already held must not double-trigger.
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_DPAD_DOWN, ly: -0.9, ..Default::default() },
                &mut out,
                false,
            );
            assert!(held.due(t0 + first - Duration::from_millis(1), first, repeat).next().is_none());

            // Exact initial delay fires first repeat; immediate re-poll at same instant does not double-trigger.
            let t1 = t0 + first;
            assert_eq!(held.due(t1, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
            assert!(held.due(t1, first, repeat).next().is_none());
            assert!(held.due(t1 + repeat - Duration::from_millis(1), first, repeat).next().is_none());

            // Releasing D-pad while stick stays held continues the steady repeat cadence smoothly.
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: 0, ly: -0.9, ..Default::default() },
                &mut out,
                false,
            );
            let t2 = t1 + repeat;
            assert_eq!(held.due(t2, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
            assert!(held.due(t2, first, repeat).next().is_none());

            // Returning to neutral clears the timer so a fresh press starts with the full initial delay again.
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: 0, ly: 0.0, ..Default::default() },
                &mut out,
                false,
            );
            assert!(held.due(t2 + repeat, first, repeat).next().is_none());

            let t3 = t2 + repeat + Duration::from_millis(20);
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_DPAD_DOWN, ..Default::default() },
                &mut out,
                false,
            );
            assert_eq!(held.due(t3, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
            assert!(held.due(t3 + repeat, first, repeat).next().is_none());
            assert_eq!(held.due(t3 + first, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
        }
    }

    #[test]
    fn rapid_direction_reversal_fires_immediately_and_resets_acceleration() {
        let (first, repeat) = repeat_times(1);
        let mut held = HeldDirections::default();
        let mut out = Vec::new();
        let mut now = Instant::now();

        // Hold stick Down long enough to enter fast-scroll acceleration.
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, ly: -0.9, ..Default::default() },
            &mut out,
            false,
        );
        assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
        now += first;
        for _ in 0..10 {
            assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
            let wait = held.next_deadline().unwrap().saturating_duration_since(now);
            now += wait;
        }
        assert!(held.repeat_count[1] >= 10);

        // Snap directly from Down (-0.9) to Up (+0.9) without a neutral sample.
        // Up must fire on the very same frame (<1 frame) with zero ghost Down,
        // and must start fresh with the full initial delay (no inherited acceleration).
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, ly: 0.9, ..Default::default() },
            &mut out,
            false,
        );
        assert_eq!(held.repeat_count[1], 0);
        assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Up]);
        assert!(held.due(now + first - Duration::from_millis(1), first, repeat).next().is_none());
        assert_eq!(held.due(now + first, first, repeat).collect::<Vec<_>>(), [Dir::Up]);
        assert!(held.due(now + first + repeat - Duration::from_millis(1), first, repeat).next().is_none());
        assert_eq!(held.due(now + first + repeat, first, repeat).collect::<Vec<_>>(), [Dir::Up]);

        // Rapid D-pad Left -> Right reversal also fires immediately with no ghost Left.
        let t_dpad = now + first + repeat + Duration::from_millis(5);
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_DPAD_LEFT, ..Default::default() },
            &mut out,
            false,
        );
        assert_eq!(held.due(t_dpad, first, repeat).collect::<Vec<_>>(), [Dir::Left]);
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_DPAD_RIGHT, ..Default::default() },
            &mut out,
            false,
        );
        assert_eq!(held.due(t_dpad + Duration::from_millis(8), first, repeat).collect::<Vec<_>>(), [Dir::Right]);

        // Rapid right-stick scroll reversal skips neutral and fires immediately.
        let t_scroll = t_dpad + Duration::from_millis(16);
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, ry: -0.9, ..Default::default() },
            &mut out,
            false,
        );
        assert_eq!(held.due_scroll(t_scroll), Some(1));
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, ry: 0.9, ..Default::default() },
            &mut out,
            false,
        );
        assert_eq!(held.due_scroll(t_scroll + Duration::from_millis(10)), Some(-1));
    }

    #[test]
    fn repeat_acceleration_ramps_smoothly_and_clamps_at_floor() {
        // Normal initial delay stays within the comfortable 320–380ms window.
        let normal_first = repeat_times(1).0;
        assert!(normal_first >= Duration::from_millis(320) && normal_first <= Duration::from_millis(380));

        // Top-speed floors preserve slow > normal > fast ordering.
        assert!(repeat_floor(repeat_times(0).1) > repeat_floor(repeat_times(1).1));
        assert!(repeat_floor(repeat_times(1).1) > repeat_floor(repeat_times(2).1));

        for level in [0u8, 1, 2] {
            let (first, repeat) = repeat_times(level);
            let floor = repeat_floor(repeat);
            assert!(floor >= FAST_REPEAT_FLOOR.min(repeat));
            assert!(floor < repeat);
            assert_eq!(accelerated_repeat(repeat, 0), repeat);

            let mut held = HeldDirections::default();
            let mut out = Vec::new();
            let mut now = Instant::now();
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_DPAD_DOWN, ..Default::default() },
                &mut out,
                false,
            );
            assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Down]);

            now += first;
            let mut prev_interval = repeat;
            let mut saw_faster_than_base = false;
            for step in 0..24 {
                assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
                let interval = held.next_deadline().unwrap().saturating_duration_since(now);
                if step == 0 {
                    assert_eq!(interval, repeat);
                }
                assert!(interval <= prev_interval, "level {level} step {step}: {interval:?} > {prev_interval:?}");
                assert!(interval >= floor, "level {level} step {step}: {interval:?} < {floor:?}");
                if interval < repeat {
                    saw_faster_than_base = true;
                }
                prev_interval = interval;
                now += interval;
            }
            assert!(saw_faster_than_base, "level {level} should accelerate below base repeat");
            assert_eq!(prev_interval, floor, "level {level} should clamp cleanly at floor");
        }
    }

    #[test]
    fn ghost_repeat_cancelled_on_release_and_overlay_switch_until_neutral() {
        for boundary in [Press::A, Press::B, Press::Guide, Press::Start, Press::QuickAccess, Press::ToggleOsk] {
            assert!(is_repeat_boundary(boundary));
        }
        for non_boundary in [Press::X, Press::Y, Press::Screenshot, Press::SaveClip, Press::Lb, Press::Rb] {
            assert!(!is_repeat_boundary(non_boundary));
        }

        let (first, repeat) = repeat_times(1);
        let mut held = HeldDirections::default();
        let mut out = Vec::new();
        let now = Instant::now();

        // Arm both D-pad Down and right-stick scroll, then trigger an overlay switch
        // (e.g. closing QAM/Menu/OSK via B / Guide / QuickAccess / ToggleOsk).
        let held_sample = client::LauncherPadSample { id: 1, buttons: BTN_DPAD_DOWN, ry: -0.9, ..Default::default() };
        held.update_sample_with_swap(&held_sample, &mut out, false);
        assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
        assert_eq!(held.due_scroll(now), Some(1));

        held.cancel_repeats();
        assert_eq!(held.next_deadline(), None);

        // Still holding Down and right-stick scroll after overlay close must emit zero ghost repeats.
        held.update_sample_with_swap(&held_sample, &mut out, false);
        assert!(held.due(now + first, first, repeat).next().is_none());
        assert_eq!(held.due_scroll(now + first), None);
        assert_eq!(held.next_deadline(), None);

        // Pressing a fresh orthogonal direction works immediately while the old held direction stays suppressed.
        let ortho = client::LauncherPadSample { id: 1, buttons: BTN_DPAD_DOWN | BTN_DPAD_RIGHT, ry: -0.9, ..Default::default() };
        held.update_sample_with_swap(&ortho, &mut out, false);
        assert_eq!(held.due(now + first, first, repeat).collect::<Vec<_>>(), [Dir::Right]);
        assert_eq!(held.due_scroll(now + first), None);

        // Returning to neutral clears suppression so subsequent fresh presses respond immediately.
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, ..Default::default() }, &mut out, false);
        assert_eq!(held.next_deadline(), None);
        held.update_sample_with_swap(&held_sample, &mut out, false);
        assert_eq!(held.due(now + first * 2, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
        assert_eq!(held.due_scroll(now + first * 2), Some(1));

        // Releasing a stick to neutral cancels the pending deadline immediately (even before due() runs).
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, ly: -0.9, ..Default::default() }, &mut out, false);
        assert_eq!(held.due(now + first * 3, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
        assert!(held.next_deadline().is_some());
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, ly: 0.0, ..Default::default() }, &mut out, false);
        assert_eq!(held.next_deadline(), None);
    }

    #[test]
    fn m29ye_lb_first_magnifier_keeps_plain_lb_and_peer_guides_independent() {
        let now = Instant::now();
        let pair = BTN_LB | BTN_GUIDE;
        let window = super::super::quick_access::chord_bridge::GUIDE_CHORD_WINDOW;
        let shortly = now + Duration::from_millis(5);
        let release = now + Duration::from_millis(15);
        let step = |pad: &mut HeldDirections, out: &mut Vec<Press>, id, buttons, at| {
            pad.update_sample_with_swap_at(
                &client::LauncherPadSample { id, buttons, ..Default::default() },
                out,
                false,
                at,
            );
        };

        for tail in [0, BTN_LB, BTN_GUIDE] {
            let mut pad = HeldDirections::default();
            let mut out = Vec::new();
            step(&mut pad, &mut out, 1, BTN_LB, now);
            assert!(out.is_empty());
            assert_eq!(pad.next_deadline(), Some(now + window));
            step(&mut pad, &mut out, 1, pair, shortly);
            assert_eq!(out, [Press::ToggleMagnifier]);
            assert_eq!(pad.next_deadline(), None);
            step(&mut pad, &mut out, 1, pair, shortly);
            step(&mut pad, &mut out, 1, tail, release);
            step(&mut pad, &mut out, 1, 0, release);
            assert_eq!(out, [Press::ToggleMagnifier]);
            assert!(pad.due_chords(now + window).is_empty());
        }

        for timer_first in [false, true] {
            let mut pad = HeldDirections::default();
            let mut out = Vec::new();
            step(&mut pad, &mut out, 1, BTN_LB, now);
            let expires = now + window;
            if timer_first {
                out.extend(pad.due_chords(expires));
            }
            step(&mut pad, &mut out, 1, pair, expires);
            out.extend(pad.due_chords(expires));
            step(&mut pad, &mut out, 1, BTN_LB, expires + Duration::from_millis(1));
            step(&mut pad, &mut out, 1, 0, expires + Duration::from_millis(2));
            assert_eq!(out, [Press::Lb, Press::Guide]);
        }

        let mut left = HeldDirections::default();
        let mut peer = HeldDirections::default();
        let mut out = Vec::new();
        step(&mut left, &mut out, 1, BTN_LB, now);
        step(&mut peer, &mut out, 2, BTN_GUIDE, shortly);
        step(&mut peer, &mut out, 2, 0, release);
        // Guide's navigation boundary must neither promote nor spend the
        // unrelated pad's ordinary LB.
        left.cancel_repeats();
        step(&mut left, &mut out, 1, 0, release);
        assert_eq!(out, [Press::Guide, Press::Lb]);
        step(&mut left, &mut out, 1, BTN_GUIDE, release);
        step(&mut left, &mut out, 1, 0, release);
        assert_eq!(out, [Press::Guide, Press::Lb, Press::Guide]);

        // The LB can start again after an ordinary release. A simultaneous,
        // established Guide partner does not get displaced by reverse LB.
        for (bit, expected) in [(BTN_X, Press::ToggleOsk), (BTN_BACK, Press::SaveClip)] {
            let mut pad = HeldDirections::default();
            let mut out = Vec::new();
            step(&mut pad, &mut out, 1, BTN_LB, now);
            step(&mut pad, &mut out, 1, pair | bit, shortly);
            assert_eq!(out, [expected]);
            step(&mut pad, &mut out, 1, 0, release);
            assert_eq!(out, [expected, Press::Lb]);
        }
    }

    #[test]
    fn m43g_sheet_edges_reject_unpainted_peer_disconnect_release_and_duplicates() {
        let (pad, show, edge) = super::m43g_sheet_events();
        let PadEvent::GuideChordSheet(true, Some(hold)) = show else { panic!("missing hold") };
        let PadEvent::GuideSheetZoom(edge) = edge else { panic!("missing chord") };
        let mut route = menu_chords::GuideZoom::default();
        route.sheet(true, Some(hold.clone()), Some(7_u64));
        route.edge(&edge, true);
        assert_eq!(route.take(), None, "never painted");
        route.presented(true);
        let (peer, _, other) = super::m43g_sheet_events();
        let PadEvent::GuideSheetZoom(other) = other else { panic!("missing peer") };
        route.edge(&other, true);
        route.edge(&edge, false);
        assert_eq!(route.take(), None, "wrong source or obsolete visit");
        route.edge(&edge, true);
        route.edge(&edge, true);
        route.sheet(false, None, None);
        assert_eq!(route.take(), Some(7));
        assert_eq!(route.take(), None);
        route.sheet(true, Some(hold.clone()), Some(9));
        route.presented(true);
        route.sheet(false, None, None);
        route.edge(&edge, true);
        assert_eq!(route.take(), None, "release alone cannot hand off");
        route.sheet(true, Some(hold.clone()), Some(11));
        route.presented(true);
        route.edge(&edge, true);
        drop(pad);
        assert_eq!(route.take(), None, "source revoked with an edge already queued");
        assert!(other.live());
        drop(peer);
    }

    #[test]
    fn guide_chords_wire_magnifier_brightness_and_force_quit_without_breaking_existing() {
        let mut held = HeldDirections::default();
        let mut out = Vec::new();

        // 1. Guide + LB emits ToggleMagnifier and suppresses bare Guide on release.
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() }, &mut out, false);
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | BTN_LB, ..Default::default() }, &mut out, false);
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, ..Default::default() }, &mut out, false);
        assert_eq!(out, [Press::ToggleMagnifier]);

        // 2. Guide + LS up emits BrightnessStep(+1) without arming directional focus movement.
        out.clear();
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() }, &mut out, false);
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ly: 0.9, ..Default::default() }, &mut out, false);
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, ..Default::default() }, &mut out, false);
        assert_eq!(out, [Press::BrightnessStep(1)]);
        assert!(!held.stick.contains(&true));

        // Same Guide hold, neutral then another push, reversal without neutral,
        // and Guide released before the stick. The old stick is not navigation,
        // but an independent D-pad edge is still usable in that very sample.
        out.clear();
        let now = Instant::now();
        let first = Duration::from_millis(380);
        let repeat = Duration::from_millis(90);
        let sample = |buttons, lx, ly| client::LauncherPadSample { id: 1, buttons, lx, ly, ..Default::default() };
        for (buttons, lx, ly) in [(BTN_GUIDE, 0.0, 0.9), (BTN_GUIDE, 0.0, 0.0),
            (BTN_GUIDE, 0.0, 0.9), (BTN_GUIDE, 0.0, -0.9)]
        {
            held.update_sample_with_swap(&sample(buttons, lx, ly), &mut out, false);
            assert!(held.due(now, first, repeat).next().is_none());
        }
        assert_eq!(out, [Press::BrightnessStep(1), Press::BrightnessStep(1), Press::BrightnessStep(-1)]);
        held.update_sample_with_swap(&sample(BTN_DPAD_RIGHT, 0.0, -0.9), &mut out, false);
        assert!(held.guide_ls_release_fence);
        assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Right]);
        assert!(held.due_chords(now + first).is_empty());
        // Rotate the same analog stick without a neutral sample.
        held.update_sample_with_swap(&sample(0, 0.9, 0.0), &mut out, false);
        assert!(held.due(now + first, first, repeat).next().is_none());
        held.update_sample_with_swap(&sample(0, 0.0, 0.0), &mut out, false);
        assert!(!held.guide_ls_release_fence);
        held.update_sample_with_swap(&sample(0, 0.0, 0.9), &mut out, false);
        assert_eq!(held.due(now + first, first, repeat).collect::<Vec<_>>(), [Dir::Up]);
        held.update_sample_with_swap(&sample(0, 0.0, 0.0), &mut out, false);
        assert_eq!(out, [Press::BrightnessStep(1), Press::BrightnessStep(1), Press::BrightnessStep(-1)]);

        // 3. Guide + B held >= 1500ms emits ForceQuitPrompt via GuideChordRecognizer.
        out.clear();
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() }, &mut out, false);
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | BTN_B, ..Default::default() }, &mut out, false);
        assert!(out.is_empty());
        let deadline = held.guide_b_deadline.expect("Guide+B hold arms deadline");
        let fired = held.due_chords(deadline + Duration::from_millis(10));
        assert_eq!(fired, [Press::ForceQuitPrompt]);
        held.update_sample_with_swap(&client::LauncherPadSample { id: 1, ..Default::default() }, &mut out, false);
        assert!(out.is_empty(), "bare Guide must not fire after ForceQuitPrompt chord");
    }

    #[test]
    fn w53_guide_release_classifies_the_sample_before_the_due_tick() {
        let sample = |buttons| client::LauncherPadSample { id: 1, buttons, ..Default::default() };
        let down_at = Instant::now();
        let deadline = down_at + CHORD_SHEET_HOLD_DELAY;
        for hide_sheet in [false, true] {
            for (release_at, short) in [
                (down_at + Duration::from_millis(75), true),
                (deadline - Duration::from_millis(1), true),
                (deadline, false),
                (deadline + Duration::from_millis(1), false),
                (deadline + Duration::from_secs(1), false),
            ] {
                let mut pad = HeldDirections::default();
                let mut out = Vec::new();
                pad.update_sample_with_swap_at(&sample(BTN_GUIDE), &mut out, false, down_at);
                assert!(out.is_empty());
                if hide_sheet {
                    pad.hide_guide_sheet(); // background reader: no visual timer
                    assert_eq!(pad.next_deadline(), None);
                }
                // Match worker ordering: the release sample is consumed first.
                pad.update_sample_with_swap_at(&sample(0), &mut out, false, release_at);
                let expected: &[Press] = if short { &[Press::Guide] } else { &[] };
                assert_eq!(out.as_slice(), expected);
                if hide_sheet {
                    assert_eq!(out.iter().copied().filter(|p| is_background_hotkey(*p)).count(), if short { 1 } else { 0 });
                }
                assert!(pad.due_chords(release_at).is_empty());
                assert!(!pad.guide_sheet_shown);
                assert_eq!(pad.guide_tap_until, None);
                assert_eq!(pad.next_deadline(), None);
            }
        }
    }

    #[test]
    fn w53_guide_late_release_does_not_replay_view_chord_or_poison_a_peer() {
        let sample = |id, buttons| client::LauncherPadSample { id, buttons, ..Default::default() };
        let at = Instant::now();
        let deadline = at + CHORD_SHEET_HOLD_DELAY;
        let mut old_pad = HeldDirections::default();
        let mut peer = HeldDirections::default();
        let mut out = Vec::new();
        old_pad.update_sample_with_swap_at(&sample(1, BTN_GUIDE), &mut out, false, at);
        peer.update_sample_with_swap_at(&sample(2, BTN_GUIDE), &mut out, false, deadline);
        old_pad.update_sample_with_swap_at(&sample(1, BTN_GUIDE | BTN_BACK), &mut out, false, deadline);
        assert_eq!(out, [Press::SaveClip]);
        let released_at = deadline + Duration::from_millis(1);
        old_pad.update_sample_with_swap_at(&sample(1, 0), &mut out, false, released_at);
        assert!(old_pad.due_chords(released_at).is_empty());
        assert!(!old_pad.guide_sheet_shown);
        peer.update_sample_with_swap_at(&sample(2, 0), &mut out, false, released_at);
        assert_eq!(out, [Press::SaveClip, Press::Guide]);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_guide_release_respects_focus_and_replacement_rebaseline() {
        let held = client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() };
        let neutral = client::LauncherPadSample { buttons: 0, ..held };
        let at = Instant::now();
        for replaced in [false, true] {
            let mut pad = HeldDirections::default();
            let mut out = Vec::new();
            pad.update_sample_with_swap_at(&held, &mut out, false, at);
            if replaced {
                // Reader discards the old source, even if its numeric ID recurs.
                pad = HeldDirections::baseline(held);
            } else {
                // Reader uses this same retirement on a focus/input epoch change.
                pad.rebaseline(held);
            }
            // Even an otherwise valid short release can't revive a retired hold.
            let end = at + Duration::from_millis(100);
            let mut release = neutral;
            pad.suppress_held(&mut release);
            pad.update_sample_with_swap_at(&release, &mut out, false, end);
            assert!(pad.due_chords(at + CHORD_SHEET_HOLD_DELAY).is_empty());
            assert!(out.is_empty());
            assert!(!pad.guide_sheet_shown);
            assert_eq!(pad.guide_tap_until, None);
            let fresh_at = at + CHORD_SHEET_HOLD_DELAY;
            let mut fresh = held;
            pad.suppress_held(&mut fresh);
            pad.update_sample_with_swap_at(&fresh, &mut out, false, fresh_at);
            pad.update_sample_with_swap_at(&neutral, &mut out, false, fresh_at + Duration::from_millis(75));
            assert_eq!(out, [Press::Guide]);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_retired_guide_rb_view_never_leaks_bare_action() {
        let raw = |id, buttons| client::LauncherPadSample { id, buttons, ..Default::default() };
        let start = Instant::now();
        let step = |pad: &mut HeldDirections, id, buttons, millis| {
            let mut sample = raw(id, buttons);
            let mut out = Vec::new();
            pad.suppress_held(&mut sample);
            Navigation::default().update_with(pad, &sample, &mut out, |pad, sample, out| {
                pad.update_sample_with_swap_at(sample, out, false, start + Duration::from_millis(millis));
            });
            out
        };

        for (partner, standalone, capture) in [
            (BTN_RB, Press::Rb, Press::Screenshot),
            (BTN_BACK, Press::Select, Press::SaveClip),
        ] {
            let pair = BTN_GUIDE | partner;
            for first in [BTN_GUIDE, partner, pair] {
                for replacement in [false, true] {
                    // The production source map drops a disappeared pad; a
                    // replacement sharing its numeric ID starts from its own raw baseline.
                    let mut pad = HeldDirections::default();
                    if replacement {
                        assert_eq!(step(&mut pad, 1, pair, 0), [capture]);
                        pad = HeldDirections::baseline(raw(1, first));
                    } else {
                        step(&mut pad, 1, first, 0);
                        pad.rebaseline(raw(1, first));
                    }
                    let mut peer = HeldDirections::baseline(raw(2, 0));
                    for (buttons, millis) in [
                        (first, 1), (pair, 5), (pair, 20), (partner, 40), (BTN_GUIDE, 50),
                        (partner, 60), (pair, 549), (partner, 550), (BTN_GUIDE, 551), (0, 552),
                    ] {
                        assert!(step(&mut pad, 1, buttons, millis).is_empty());
                        assert!(pad.due_chords(start + Duration::from_millis(millis)).is_empty());
                        assert!(!pad.guide_down && !pad.guide_sheet_shown);
                        assert_eq!(pad.guide_tap_until, None);
                        if millis == 20 {
                            assert_eq!(step(&mut peer, 2, partner, millis), [standalone]);
                            assert!(step(&mut peer, 2, 0, millis + 1).is_empty());
                            assert_eq!(step(&mut peer, 2, pair, millis + 2), [capture]);
                        }
                        if millis == 40 && !replacement {
                            pad.rebaseline(raw(1, partner));
                        }
                    }
                    assert!(step(&mut pad, 1, BTN_GUIDE, 600).is_empty());
                    assert_eq!(step(&mut pad, 1, 0, 1149), [Press::Guide]);
                    assert!(step(&mut pad, 1, BTN_GUIDE, 1200).is_empty());
                    assert!(step(&mut pad, 1, 0, 1750).is_empty());
                    assert_eq!(step(&mut pad, 1, partner, 1751), [standalone]);
                    assert!(step(&mut pad, 1, 0, 1752).is_empty());
                    assert_eq!(step(&mut pad, 1, pair, 1800), [capture]);
                    assert!(step(&mut pad, 1, pair, 1801).is_empty());
                    assert!(step(&mut pad, 1, 0, 1802).is_empty());
                }
            }
            let mut pad = HeldDirections::baseline(raw(1, 0));
            assert_eq!(step(&mut pad, 1, pair, 0), [capture]);
            for (buttons, millis) in [
                (pair, 5), (partner, 10), (pair, 15), (partner, 40), (BTN_GUIDE | BTN_X, 50),
                (BTN_GUIDE, 549), (partner, 550), (pair, 551), (0, 552),
            ] {
                assert!(step(&mut pad, 1, buttons, millis).is_empty());
                assert!(pad.due_chords(start + Duration::from_millis(millis)).is_empty());
                assert!(!pad.guide_sheet_shown);
            }
            assert_eq!(step(&mut pad, 1, pair, 600), [capture]);

            let mut held = HashMap::from([(1, HeldDirections::baseline(raw(1, 0))),
                (2, HeldDirections::baseline(raw(2, 0)))]);
            let mut actual = Vec::new();
            for (one, two) in [
                (Some(0), 0), (Some(pair), 0), (None, 0), (Some(partner), partner),
                (Some(pair), 0), (Some(partner), 0), (Some(0), 0), (Some(pair), 0), (Some(0), 0),
            ] {
                let mut pads = vec![raw(2, two)];
                pads.extend(one.map(|buttons| raw(1, buttons)));
                held.retain(|id, _| pads.iter().any(|sample| sample.id == *id));
                let mut navigation = Navigation::default();
                for mut sample in pads {
                    let pad = held.entry(sample.id).or_insert_with(|| HeldDirections::baseline(sample));
                    pad.suppress_held(&mut sample);
                    navigation.update(pad, &sample, &mut actual);
                }
            }
            assert_eq!(actual, [capture, standalone, capture]);
        }

        let mut pad = HeldDirections::baseline(raw(1, 0));
        let mut reader = ReaderViewChord::default();
        let offer = ReaderViewTicket::fixture();
        let pair = BTN_GUIDE | BTN_BACK;
        let mut tickets = 0;
        for (millis, buttons) in [0, BTN_GUIDE, pair, BTN_BACK, pair, BTN_BACK, 0, pair, 0]
            .into_iter().enumerate()
        {
            let sample = raw(1, buttons);
            let frame = LauncherPadFrame { connected: 1, pads: vec![sample] };
            let claim = reader.observe(&frame, Some(offer), true);
            let mut out = step(&mut pad, 1, buttons, millis as u64);
            if let Some(claim) = ReaderViewClaim::for_sample(claim, &sample, true)
                && let Some(ticket) = claim.take_save_clip(1, 0, &mut out)
            {
                assert_eq!(ticket, offer);
                tickets += 1;
            }
            assert!(out.is_empty());
        }
        assert_eq!(tickets, 2);
    }

    #[test]
    fn hold_guide_chord_sheet_deadline_suppresses_tap_and_cancels_on_chord() {
        let mut held = HeldDirections::default();
        let mut out = Vec::new();

        // 1. Quick Guide tap (< 550ms) emits Press::Guide and clears deadline.
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
            &mut out,
            false,
        );
        assert!(out.is_empty());
        let deadline = held.guide_sheet_deadline.expect("Guide press must arm chord sheet deadline");
        assert_eq!(held.next_deadline(), Some(deadline));
        assert!(!held.guide_sheet_shown);
        // Before 550ms, due_chords must not show the chord sheet.
        assert!(held.due_chords(deadline - Duration::from_millis(1)).is_empty());
        assert!(!held.guide_sheet_shown);
        // Releasing before 550ms emits Press::Guide and clears deadline.
        held.update_sample_with_swap_at(
            &client::LauncherPadSample { id: 1, ..Default::default() },
            &mut out,
            false,
            deadline - Duration::from_millis(1),
        );
        assert_eq!(out, [Press::Guide]);
        assert!(!held.guide_sheet_shown);
        assert_eq!(held.guide_sheet_deadline, None);
        assert_eq!(held.next_deadline(), None);

        // 2. Holding Guide >= 550ms shows the chord sheet and suppresses bare Press::Guide on release.
        out.clear();
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
            &mut out,
            false,
        );
        let deadline = held.guide_sheet_deadline.expect("Guide press must arm deadline");
        assert!(held.due_chords(deadline).is_empty());
        assert!(held.guide_sheet_shown);
        assert_eq!(held.guide_sheet_deadline, None);
        assert_eq!(held.next_deadline(), None);
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, ..Default::default() },
            &mut out,
            false,
        );
        assert!(out.is_empty(), "releasing Guide after showing chord sheet must suppress bare Press::Guide");
        assert!(!held.guide_sheet_shown);

        // 3. Pressing any chord while sheet is visible immediately hides it and fires the chord.
        for (partner_bit, expected) in [
            (BTN_A, Press::QuickAccess),
            (BTN_X, Press::ToggleOsk),
            (BTN_RB, Press::Screenshot),
            (BTN_LB, Press::ToggleMagnifier),
            (BTN_BACK, Press::SaveClip),
        ] {
            out.clear();
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
                &mut out,
                false,
            );
            let deadline = held.guide_sheet_deadline.unwrap();
            let _ = held.due_chords(deadline);
            assert!(held.guide_sheet_shown);
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | partner_bit, ..Default::default() },
                &mut out,
                false,
            );
            assert_eq!(out, [expected]);
            assert!(!held.guide_sheet_shown, "chord {expected:?} must hide chord sheet immediately");
            assert_eq!(held.guide_sheet_deadline, None);
            held.update_sample_with_swap(
                &client::LauncherPadSample { id: 1, ..Default::default() },
                &mut out,
                false,
            );
            assert_eq!(out, [expected], "Guide release after chord must not emit bare Guide");
        }

        // 4. Chord pressed before 550ms cancels the pending deadline so sheet never appears.
        out.clear();
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
            &mut out,
            false,
        );
        let deadline = held.guide_sheet_deadline.unwrap();
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ly: 0.9, ..Default::default() },
            &mut out,
            false,
        );
        assert_eq!(out, [Press::BrightnessStep(1)]);
        assert_eq!(held.guide_sheet_deadline, None);
        assert!(!held.guide_sheet_shown);
        let _ = held.due_chords(deadline + CHORD_SHEET_HOLD_DELAY);
        assert!(!held.guide_sheet_shown);
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, ..Default::default() },
            &mut out,
            false,
        );
        // Simultaneous Guide and stick release needs no extra neutral frame.
        assert!(!held.guide_ls_release_fence);
        assert!(!held.guide_ls_owned);
        let now = Instant::now();
        let first = Duration::from_millis(380);
        let repeat = Duration::from_millis(90);
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, ly: -0.9, ..Default::default() },
            &mut out, false,
        );
        assert_eq!(held.due(now, first, repeat).collect::<Vec<_>>(), [Dir::Down]);
        // Turn the still-displaced stick into a new authorized Guide chord.
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ly: -0.9, ..Default::default() },
            &mut out, false,
        );
        assert_eq!(out, [Press::BrightnessStep(1), Press::BrightnessStep(-1)]);
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, ly: -0.9, ..Default::default() },
            &mut out, false,
        );
        // Re-press Guide before stick neutral: no old-tail brightness.
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ly: -0.9, ..Default::default() },
            &mut out, false,
        );
        assert!(held.due(now, first, repeat).next().is_none());
        assert_eq!(out, [Press::BrightnessStep(1), Press::BrightnessStep(-1)]);
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
            &mut out, false,
        );
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ly: 0.9, ..Default::default() },
            &mut out, false,
        );
        assert_eq!(out, [Press::BrightnessStep(1), Press::BrightnessStep(-1), Press::BrightnessStep(1)]);
        assert!(!held.guide_sheet_shown && held.guide_sheet_deadline.is_none());
    }

    #[test]
    fn hold_guide_b_force_quit_never_flashes_chord_sheet() {
        let mut held = HeldDirections::default();
        let mut out = Vec::new();

        // Press Guide, then press B to begin a sustained ForceQuitPrompt hold.
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE, ..Default::default() },
            &mut out,
            false,
        );
        let sheet_deadline = held.guide_sheet_deadline.expect("Guide press arms chord sheet deadline");
        held.update_sample_with_swap(
            &client::LauncherPadSample { id: 1, buttons: BTN_GUIDE | BTN_B, ..Default::default() },
            &mut out,
            false,
        );
        assert!(out.is_empty());
        assert_eq!(held.guide_sheet_deadline, None, "Guide+B press must cancel pending chord sheet deadline");
        assert!(!held.guide_sheet_shown, "Guide+B press must not show chord sheet");
        assert!(!held.guide_chorded, "Guide+B initial press must not mark guide_chorded before ForceQuitPrompt");

        let force_quit_deadline = held.guide_b_deadline.expect("Guide+B press arms force-quit deadline");
        // Crossing 550ms (CHORD_SHEET_HOLD_DELAY) while holding Guide+B must never flash the chord sheet.
        let before_force_quit = (sheet_deadline + Duration::from_millis(50))
            .min(force_quit_deadline - Duration::from_millis(1));
        assert!(held.due_chords(before_force_quit).is_empty());
        assert!(!held.guide_sheet_shown, "crossing 550ms during Guide+B hold must never activate chord sheet");

        // Completing the sustained hold fires ForceQuitPrompt without ever showing the chord sheet.
        let fired = held.due_chords(force_quit_deadline + Duration::from_millis(10));
        assert_eq!(fired, [Press::ForceQuitPrompt]);
        assert!(!held.guide_sheet_shown);
        assert!(held.guide_chorded);
    }
}

#[cfg(test)]
#[test]
fn button_hint_preference_round_trips_and_auto_is_default() {
    assert_eq!(ButtonHintMode::default(), ButtonHintMode::Auto);
    for mode in ButtonHintMode::ALL {
        let encoded = serde_json::to_string(&mode).unwrap();
        assert_eq!(serde_json::from_str::<ButtonHintMode>(&encoded).unwrap(), mode);
    }
}

#[cfg(test)]
mod w12_pad_voice_tests {
    use super::*;
    fn p(id:u32,buttons:u16)->client::LauncherPadSample{client::LauncherPadSample{id,buttons,..Default::default()}}
    fn w28_state(key:&str) -> (client::State, model::voice::VoiceCallScope) {
        use model::voice::{Call,CallPhase,CallTarget,VoiceCallScope,VoiceSessionScope};
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let target = CallTarget::Friend(42);
        let voice = VoiceCallScope { session, generation: 9, target };
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = session.account;
        state.account = "fixture".into();
        state.voice_session_scope = Some(session);
        state.voice_call_scope = Some(voice);
        state.voice.call = Some(Call { target, phase: CallPhase::InCall, people: Vec::new(),
            muted: true, deaf: false, mic_problem: Some("prior fixture fault".into()), speaker_problem: None });
        state.voice_settings.push_to_talk = true;
        state.voice_settings.push_to_talk_key = key.into();
        state.voice_settings.input = Some("fixture-endpoint".into());
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.capture = Some((voice, 0));
        (state,voice)
    }

    #[test]
    fn w28_shared_live_scope_requires_positive_grant_and_exact_capture_both_routes() {
        for key in ["V","PadL3","PadR3"] {
            let (mut state,call) = w28_state(key);
            assert!(live_ptt_call(&state).is_none()); // listening, despite capture ticket
            state.voice.call.as_mut().unwrap().muted = false; // actor's fresh explicit grant
            assert_eq!(live_ptt_call(&state),Some(PttCallScope{call,capture_revision:0}));
            assert!(state.voice.call.as_ref().unwrap().mic_problem.is_some()); // no false UI clear
            state.voice_settings.readback.capture = Some((call,1));
            assert_eq!(live_ptt_call(&state),Some(PttCallScope{call,capture_revision:1}));
            let stale = model::voice::VoiceCallScope { generation: 8, ..call };
            state.voice_settings.readback.capture = Some((stale,1));
            assert!(live_ptt_call(&state).is_none());
            state.voice_settings.readback.capture = Some((call,1));
            state.voice_settings.readback.input_device.pending = Some((model::voice::VoiceSettingsTicket {
                session: call.session, call: Some(call), revision: 1, request: 4 }, Some("new".into())));
            assert!(live_ptt_call(&state).is_none());
            state.voice_settings.readback.input_device.pending = None;
            state.voice_settings.readback.session = None;
            assert!(live_ptt_call(&state).is_none());
            state.voice_settings.readback.session = Some(call.session);
            state.voice.call.as_mut().unwrap().phase = model::voice::CallPhase::Reconnecting;
            assert!(live_ptt_call(&state).is_none());
            state.voice.call.as_mut().unwrap().phase = model::voice::CallPhase::InCall;
            state.voice_session_scope = Some(model::voice::VoiceSessionScope { epoch: 4, ..call.session });
            assert!(live_ptt_call(&state).is_none());
            state.voice_session_scope = Some(call.session);
            state.voice_settings.push_to_talk_key = "Space".into();
            assert!(live_ptt_call(&state).is_none());
        }
    }

    #[test]
    fn w28_fault_clear_only_preserves_same_grant_with_opened_route_proof() {
        let (mut state,call) = w28_state("V");
        let muted = VoicePttFence::observe(&state);
        state.voice.call.as_mut().unwrap().muted = false;
        let grant = VoicePttFence::observe(&state);
        assert!(muted.retires(&grant)); // requires fresh physical input
        state.voice_settings.readback.input_device.verified_route = Some((call,"fixture-endpoint".into()));
        let proof = VoicePttFence::observe(&state);
        assert!(!grant.retires(&proof)); // provider Settings then State
        state.voice.call.as_mut().unwrap().mic_problem = None;
        let recovered = VoicePttFence::observe(&state);
        assert!(!proof.retires(&recovered)); // don't stop the very stream just opened
        state.voice_settings.readback.input_device.verified_route = None;
        let released = VoicePttFence::observe(&state);
        assert!(!recovered.retires(&released)); // ordinary key release already closes the stream
        state.voice.call.as_mut().unwrap().mic_problem = Some("new fixture fault".into());
        let fault = VoicePttFence::observe(&state);
        assert!(released.retires(&fault));
        state.voice.call.as_mut().unwrap().mic_problem = Some("changed fault".into());
        let changed = VoicePttFence::observe(&state);
        assert!(fault.retires(&changed));
        state.voice.call.as_mut().unwrap().mic_problem = None;
        let unproved = VoicePttFence::observe(&state);
        assert!(changed.retires(&unproved));
        state.voice.call.as_mut().unwrap().mic_problem = Some("old fault".into());
        state.voice_settings.readback.input_device.verified_route = Some((call,"other-endpoint".into()));
        let wrong_route = VoicePttFence::observe(&state);
        state.voice.call.as_mut().unwrap().mic_problem = None;
        assert!(wrong_route.retires(&VoicePttFence::observe(&state)));
        let current = VoicePttFence::observe(&state);
        state.voice_settings.readback.capture = Some((call,2));
        assert!(current.retires(&VoicePttFence::observe(&state))); // actual new grant/revoke generation
        let current = VoicePttFence::observe(&state);
        state.voice.call.as_mut().unwrap().muted = true;
        assert!(current.retires(&VoicePttFence::observe(&state)));
        assert!(live_ptt_call(&state).is_none());
    }

    #[test]
    fn w28_pad_regrant_needs_new_neutral_but_proved_recovery_keeps_active_hold() {
        let (mut state,call) = w28_state("PadL3");
        let bit = BTN_LSTICK;
        assert!(live_ptt_call(&state).is_none());
        state.voice.call.as_mut().unwrap().muted = false;
        let first = live_ptt_call(&state).unwrap();
        // Scope arm/rearm clears the sole PadVoiceEdges; old queued levels
        // cannot count, and the first neutral sample precedes any valid down.
        let mut edges = PadVoiceEdges::default();
        assert!(!edges.update(&[p(7,bit)],1,bit));
        assert!(!edges.update(&[p(7,0)],1,bit));
        assert!(edges.update(&[p(7,bit)],1,bit));
        state.voice_settings.readback.input_device.verified_route = Some((call,"fixture-endpoint".into()));
        let opened = VoicePttFence::observe(&state);
        state.voice.call.as_mut().unwrap().mic_problem = None;
        assert!(!opened.retires(&VoicePttFence::observe(&state)));
        assert_eq!(live_ptt_call(&state),Some(first));
        assert!(edges.update(&[p(7,bit)],1,bit));
        state.voice_settings.readback.capture = Some((call,1));
        assert_ne!(live_ptt_call(&state),Some(first));
        let mut new_edges = PadVoiceEdges::default();
        assert!(!new_edges.update(&[p(7,bit)],1,bit));
        assert!(!new_edges.update(&[p(7,0)],1,bit));
        assert!(new_edges.update(&[p(7,bit)],1,bit));
        state.voice.call.as_mut().unwrap().muted = true;
        assert!(live_ptt_call(&state).is_none());
    }

    #[test]
    fn m55q_consumed_hold_survives_focus_cut_but_not_disconnect_or_late_release() {
        for bit in [BTN_LSTICK, BTN_RSTICK] {
            let mut edges = PadVoiceEdges::default();
            assert!(!edges.update(&[p(7, 0), p(9, 0)], 2, bit));
            assert!(edges.update(&[p(7, bit), p(9, 0)], 2, bit));
            let mut consumed = vec![(edges.owner.unwrap(), bit)];

            // QAM and OSK do not own the voice route. Its retired edge
            // state is distinct from the consumed button sent to navigation.
            let mut reopened = PadVoiceEdges::default();
            let mut qam = [p(7, bit | BTN_GUIDE), p(9, BTN_A)];
            mask_consumed_voice_buttons(&mut consumed, &mut qam);
            assert_eq!((qam[0].buttons, qam[1].buttons), (BTN_GUIDE, BTN_A));
            let mut osk = [p(9, bit | BTN_B), p(7, bit)];
            mask_consumed_voice_buttons(&mut consumed, &mut osk);
            assert_eq!((osk[0].buttons, osk[1].buttons), (bit | BTN_B, 0));

            let mut remaining = [p(9, BTN_A)];
            mask_consumed_voice_buttons(&mut consumed, &mut remaining);
            assert!(consumed.is_empty());
            assert_eq!(remaining[0].buttons, BTN_A);
            let mut later = [p(7, bit | BTN_B)];
            mask_consumed_voice_buttons(&mut consumed, &mut later);
            assert_eq!(later[0].buttons, bit | BTN_B, "no inherited mask on a new input");

            // The producer's final up for the removed pad is not a new
            // owner's neutral proof. Reusing its ID while held stays silent.
            assert!(!reopened.update(&[p(7, 0)], 0, bit));
            assert!(!reopened.update(&[p(7, bit)], 1, bit));
            assert!(!reopened.update(&[p(7, 0)], 1, bit));
            assert!(reopened.update(&[p(7, bit)], 1, bit));
        }
    }

    #[test]
    fn m43t_fallback_same_launcher_id_replacement_requires_neutral() {
        let bit = BTN_LSTICK;
        let mut edges = PadVoiceEdges::default();
        let mut observe = |incarnation, observation, buttons| {
            edges.update_observed(&[p(7, buttons)], 1, bit,
                |pad| PadVoiceSource { id: pad.id, fallback: Some((incarnation, observation)) },
                |(a, _), (b, _)| a == b)
        };
        assert!(!observe(1, 1, 0));
        assert!(observe(1, 2, bit));
        assert!(observe(1, 3, bit), "a new sample from the same source keeps its hold");
        assert!(!observe(2, 4, bit), "a new physical owner cannot inherit the hold");
        assert!(!observe(2, 5, bit));
        assert!(!observe(2, 6, 0));
        assert!(!observe(2, 7, bit | BTN_GUIDE), "the Guide chord still wins");
        assert!(!observe(2, 8, bit), "dropping only the modifier cannot reopen PTT");
        assert!(!observe(2, 9, 0));
        assert!(observe(2, 10, bit));
        assert!(!observe(2, 11, 0));
    }

    #[test] fn w12_ptt_requires_neutral_before_each_owner_epoch(){
        let mut g=PadVoiceEdges::default();
        assert!(!g.update(&[p(7,BTN_LSTICK)],1,BTN_LSTICK)); // entry held
        assert!(!g.update(&[p(7,0)],1,BTN_LSTICK));
        assert!(g.update(&[p(7,BTN_LSTICK)],1,BTN_LSTICK));
        assert!(!g.update(&[p(8,BTN_LSTICK)],1,BTN_LSTICK)); // replacement same count
        assert!(!g.update(&[p(8,0)],1,BTN_LSTICK));
        assert!(g.update(&[p(8,BTN_LSTICK)],1,BTN_LSTICK));
        assert!(!g.update(&[],0,BTN_LSTICK));
        assert!(!g.update(&[p(8,BTN_LSTICK)],1,BTN_LSTICK));
    }
    #[test] fn w12_ptt_reorder_collision_and_modal_chord_block_rollover(){
        let mut g=PadVoiceEdges::default(); let b=BTN_RSTICK;
        assert!(!g.update(&[p(1,0),p(2,0)],2,b));
        assert!(g.update(&[p(1,b),p(2,0)],2,b));
        assert!(!g.update(&[p(2,0),p(1,b)],2,b));
        assert!(!g.update(&[p(2,0),p(1,0)],2,b));
        assert!(!g.update(&[p(2,b),p(1,b)],2,b));
        assert!(!g.update(&[p(2,b),p(1,0)],2,b));
        assert!(!g.update(&[p(2,0),p(1,0)],2,b));
        assert!(!g.update(&[p(2,b|BTN_GUIDE),p(1,0)],2,b));
        assert!(!g.update(&[p(2,b),p(1,0)],2,b));
        assert!(!g.update(&[p(2,0),p(1,0)],2,b));
        assert!(g.update(&[p(2,b),p(1,0)],2,b));
    }
}

#[cfg(test)]
#[test]
fn m4_root_voice_batch_uses_held_and_actual_modifier_events() {
    use egui::{Event, PointerButton, Pos2};
    let key = |modifiers| Event::Key {
        key: Key::F20, physical_key: Some(Key::F20), pressed: true,
        repeat: false, modifiers,
    };
    let pointer = |modifiers| Event::PointerButton {
        pos: Pos2::ZERO, button: PointerButton::Middle, pressed: true, modifiers,
    };
    assert!(!voice_modifiers_in_batch(Modifiers::NONE, &[key(Modifiers::NONE)]));
    assert!(!voice_modifiers_in_batch(Modifiers::NONE, &[pointer(Modifiers::NONE)]));
    assert!(voice_modifiers_in_batch(Modifiers::CTRL, &[key(Modifiers::NONE)]));
    assert!(voice_modifiers_in_batch(Modifiers::NONE, &[key(Modifiers::SHIFT)]));
    assert!(voice_modifiers_in_batch(Modifiers::NONE, &[pointer(Modifiers::CTRL)]));
    let changed = Event::ModifiersChanged(Modifiers::ALT);
    let released = Event::ModifiersChanged(Modifiers::NONE);
    assert!(voice_modifiers_in_batch(Modifiers::NONE, &[changed.clone(), released.clone(), key(Modifiers::NONE)]));
    assert!(voice_modifiers_in_batch(Modifiers::NONE, &[key(Modifiers::NONE), changed, released.clone()]));
    assert!(voice_modifiers_in_batch(Modifiers::CTRL, &[released.clone()]));
    assert!(!voice_modifiers_in_batch(Modifiers::NONE, &[released]));

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let ctx = ui.ctx();
        let mut raw = egui::RawInput::default();
        raw.events.push(key(Modifiers::NONE));
        ctx.input_mut(|input| input.modifiers = Modifiers::CTRL);
        assert!(super::BigPicture::root_voice_batch_blocked(&raw, root_voice_held_modifiers(ctx, &raw)));
        ctx.input_mut(|input| input.modifiers = Modifiers::NONE);
        assert!(!super::BigPicture::root_voice_batch_blocked(&raw, root_voice_held_modifiers(ctx, &raw)));
        raw.events.push(Event::ModifiersChanged(Modifiers::SHIFT));
        assert!(super::BigPicture::root_voice_batch_blocked(&raw, root_voice_held_modifiers(ctx, &raw)));
        raw.events.clear();
        raw.viewport_id = egui::ViewportId::from_hash_of("other-modifier-window");
        assert!(super::BigPicture::root_voice_batch_blocked(&raw, root_voice_held_modifiers(ctx, &raw)));
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w15_ptt_reserved_navigation_keys_never_become_capture() {
    for key in [Key::Tab,Key::Space,Key::F1,Key::F2,Key::Escape,Key::Home,Key::Q,Key::W] {
        assert!(root_navigation_key(key));
    }
    assert!(!root_navigation_key(Key::F20));
    assert_eq!(root_key_name(Key::Num1),"1");
    assert_eq!(root_key_name(Key::Backtick),"Backquote");
}
